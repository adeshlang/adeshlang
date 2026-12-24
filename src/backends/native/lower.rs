//! Native HIR to Machine IR Lowering Engine.
//!
//! Transforms typed Adesh HIR programs directly into `adesh_codegen::machine_ir::NativeModule`
//! with physical/virtual registers, stack frame allocation, C ABI runtime bindings,
//! string pool `.rodata` emission, composite data construction (objects, arrays, tuples, sets),
//! rich pretty-printing options, and branch/call relocation generation.

use crate::parsing::hir::{
    BinOp, HirExpr, HirFunction, HirLiteral, HirModule, HirPattern, HirStmt, HirType, UnaryOp,
};
use crate::parsing::hir_lower::clean_type_name;
use adesh_codegen::abi::AbiType;
use adesh_codegen::calling_convention::{
    Aapcs64CallingConvention, ArgumentLocation, AvrCallingConvention, CallingConvention,
    Dos16CallingConvention, Dsp56000CallingConvention, ReturnLocation, RiscVCallingConvention,
    SystemVI386CallingConvention, SystemVX64CallingConvention, WindowsX64CallingConvention,
    resolve_abi_call_arguments, resolve_call_arguments,
};
use adesh_codegen::machine_ir::{
    ConditionCode, MachineEhKind, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, NativeModule, PhysicalRegister, RegisterClass, VirtualRegister,
};
use adesh_codegen::opt::{SwitchCase, SwitchLowering};
use adesh_object::{
    Architecture, EmbeddedArchitecture, OperatingSystem, RuntimeProfile, TargetDescriptor,
};
use adesh_runtime::explicit_int::ExplicitIntOp;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Clone, Debug)]
pub struct LoopContext {
    pub start_label: String,
    pub step_label: String,
    pub end_label: String,
    pub idx_slot: Option<i32>,
    /// `defer_stack` depth at loop entry: `break`/`continue` must run all
    /// defers registered inside the loop body before branching out.
    pub defer_mark: usize,
    /// `tracked_scope_stack` depth at loop entry: early exits must
    /// `adesh_rt_scope_exit` every nested block scope entered inside the loop.
    pub tracked_scope_mark: usize,
}

/// Sum of `constant + scale * i` over a range, if it fits an `i64` and no
/// partial sum lies outside the range between zero and the total.
fn constant_loop_total(
    first: i64,
    limit: i64,
    inclusive: bool,
    constant: i64,
    scale: i64,
) -> Option<i64> {
    let (first, last) = (
        i128::from(first),
        i128::from(limit) - i128::from(!inclusive),
    );
    if last < first {
        return Some(0);
    }
    let term = |i: i128| {
        i128::from(scale)
            .checked_mul(i)?
            .checked_add(constant.into())
    };
    let (low, high) = (term(first)?, term(last)?);
    if (low < 0 && high > 0) || (low > 0 && high < 0) {
        return None;
    }
    let doubled = low.checked_add(high)?.checked_mul(last - first + 1)?;
    i64::try_from(doubled / 2).ok()
}

pub fn is_float_type(ty: Option<&HirType>) -> bool {
    matches!(ty, Some(HirType::Float | HirType::F64 | HirType::F32))
}

/// Types whose values are never handles. A value of any other static type may
/// be a handle at run time.
/// Builtin container methods that can leave an exception pending: `pop` on an
/// empty array, and whatever a callback throws.
fn method_can_fail(method: &str) -> bool {
    matches!(method, "pop" | "map" | "filter" | "reduce" | "forEach")
}

/// Builtin container methods that change their receiver.
fn changes_receiver(method: &str) -> bool {
    matches!(
        method,
        "push"
            | "append"
            | "pop"
            | "shift"
            | "unshift"
            | "insert"
            | "remove"
            | "clear"
            | "extend"
            | "sort"
            | "reverse"
            | "add"
            | "delete"
            | "set"
            | "set_index"
    )
}

pub(super) fn is_scalar_number_type(ty: Option<&HirType>) -> bool {
    ty.is_some_and(is_word_int_type)
        || is_float_type(ty)
        || matches!(ty, Some(HirType::Bool | HirType::Char))
}

fn is_word_int_type(ty: &HirType) -> bool {
    crate::backends::native::checked_int::int_range(ty).is_some()
}

pub fn is_f32_type(ty: Option<&HirType>) -> bool {
    matches!(ty, Some(HirType::F32))
}

pub fn is_composite_handle_type(ty: Option<&HirType>) -> bool {
    matches!(
        ty,
        Some(HirType::String)
            | Some(HirType::Array(..))
            | Some(HirType::Dict(..))
            | Some(HirType::Set(..))
            | Some(HirType::Tuple(..))
            | Some(HirType::Object)
            | Some(HirType::Class(..))
            | Some(HirType::Instance(..))
            | Some(HirType::Shared(..))
            | Some(HirType::Weak(..))
            | Some(HirType::Any)
    )
}

/// Shared parameters receive a caller-side `adesh_rt_arc_clone` that transfers
/// ownership into the callee. Those params must be released on every exit,
/// including EH cleanup pads; other parameter kinds remain caller-owned.
fn is_callee_owned_shared_param(ty: Option<&HirType>) -> bool {
    matches!(ty, Some(HirType::Shared(_)))
}

/// Packed C-ABI POD layout for Phase 18 ≤16-byte aggregate returns
/// (≤8 bytes in one INTEGER register; 9–16 bytes in an INTEGER:INTEGER pair).
#[derive(Debug, Clone)]
pub struct PodLayout {
    pub size_bits: u32,
    /// (field name, bit offset, bit width)
    pub fields: Vec<(String, u32, u32)>,
}

fn scalar_pod_bits(ty: &HirType) -> Option<u32> {
    match ty {
        HirType::Bool | HirType::I8 | HirType::U8 | HirType::Char => Some(8),
        HirType::I16 | HirType::U16 => Some(16),
        HirType::I32 | HirType::U32 => Some(32),
        HirType::Int | HirType::I64 | HirType::U64 => Some(64),
        _ => None,
    }
}

fn build_pod_layout(name: &str, fields: &[(String, HirType)]) -> Result<PodLayout, String> {
    if fields.is_empty() {
        return Err(format!("POD struct `{name}` has no fields"));
    }
    let mut bit_off = 0u32;
    let mut out = Vec::new();
    let mut max_align = 8u32;
    for (fname, fty) in fields {
        let bits = scalar_pod_bits(fty).ok_or_else(|| {
            format!(
                "POD struct `{name}` field `{fname}` has non-scalar type (Phase 18 \
                 aggregate slice only allows integer scalars)"
            )
        })?;
        if bits == 0 || !bits.is_power_of_two() {
            return Err(format!(
                "POD struct `{name}` field `{fname}` has invalid bit width {bits}"
            ));
        }
        max_align = max_align.max(bits);
        let align = bits;
        let rem = bit_off % align;
        if rem != 0 {
            bit_off = bit_off
                .checked_add(align - rem)
                .ok_or_else(|| format!("POD struct `{name}` field `{fname}` offset overflow"))?;
        }
        out.push((fname.clone(), bit_off, bits));
        bit_off = bit_off
            .checked_add(bits)
            .ok_or_else(|| format!("POD struct `{name}` size overflow"))?;
    }
    let rem = bit_off % max_align;
    if rem != 0 {
        bit_off = bit_off
            .checked_add(max_align - rem)
            .ok_or_else(|| format!("POD struct `{name}` trailing padding overflow"))?;
    }
    // Cap at 256 bytes: beyond that, native field extracts stay feasible but
    // the handwritten / libc callees we exercise stay small.
    if bit_off > 2048 {
        return Err(format!(
            "POD struct `{name}` is {bit_off} bits; Phase 18 caps scalar POD \
             aggregates at 256 bytes"
        ));
    }
    Ok(PodLayout {
        size_bits: bit_off,
        fields: out,
    })
}

/// Build an `AbiType::Struct` from a Phase 18 POD layout so SysV/AAPCS
/// return classification can choose INTEGER pair vs HiddenSret.
fn pod_layout_to_abi(layout: &PodLayout) -> AbiType {
    let fields: Vec<AbiType> = layout
        .fields
        .iter()
        .map(|(_, _, bits)| AbiType::Integer {
            bits: *bits as u16,
            is_signed: true,
        })
        .collect();
    let size = layout.size_bits.div_ceil(8) as usize;
    let align = layout
        .fields
        .iter()
        .map(|(_, _, bits)| (*bits as usize / 8).max(1))
        .max()
        .unwrap_or(1);
    AbiType::Struct {
        fields,
        size,
        align,
    }
}

pub fn hir_type_to_abi_type(ty: Option<&HirType>) -> AbiType {
    hir_type_to_abi_type_for_ptr(ty, 8).unwrap_or(AbiType::Pointer)
}

pub fn hir_type_to_abi_type_for_ptr(
    ty: Option<&HirType>,
    ptr_bytes: usize,
) -> Result<AbiType, String> {
    if !matches!(ptr_bytes, 2 | 4 | 8) {
        return Err(format!("Unsupported ABI pointer width {ptr_bytes} bytes"));
    }
    let int_bits = (ptr_bytes * 8) as u16;
    Ok(match ty {
        Some(HirType::Float) | Some(HirType::F64) => AbiType::f64(),
        Some(HirType::F32) => AbiType::f32(),
        Some(HirType::Int) | Some(HirType::I64) => AbiType::Integer {
            bits: int_bits,
            is_signed: true,
        },
        Some(HirType::U64) => AbiType::u64(),
        Some(HirType::I32) => AbiType::i32(),
        Some(HirType::U32) => AbiType::Integer {
            bits: 32,
            is_signed: false,
        },
        Some(HirType::I16) => AbiType::Integer {
            bits: 16,
            is_signed: true,
        },
        Some(HirType::U16) => AbiType::Integer {
            bits: 16,
            is_signed: false,
        },
        Some(HirType::I8) => AbiType::Integer {
            bits: 8,
            is_signed: true,
        },
        Some(HirType::U8) | Some(HirType::Bool) => AbiType::Integer {
            bits: 8,
            is_signed: false,
        },
        Some(HirType::Char) => AbiType::Integer {
            bits: 32,
            is_signed: false,
        },
        Some(HirType::Simd(_inner, lanes)) => AbiType::Vector {
            total_bytes: 16,
            lane_size: (16 / (*lanes).max(1)).min(16) as u8,
        },
        Some(HirType::Tuple(elems)) => {
            let mut fields = Vec::with_capacity(elems.len());
            for e in elems {
                fields.push(hir_type_to_abi_type_for_ptr(Some(e), ptr_bytes)?);
            }
            let mut size = 0usize;
            let mut max_align = 1usize;
            for f in &fields {
                let align = f.alignment().max(1);
                max_align = max_align.max(align);
                let rem = size % align;
                if rem != 0 {
                    size = size
                        .checked_add(align - rem)
                        .ok_or_else(|| "Tuple ABI layout offset overflow".to_string())?;
                }
                size = size
                    .checked_add(f.size_in_bytes())
                    .ok_or_else(|| "Tuple ABI layout size overflow".to_string())?;
            }
            let rem = size % max_align;
            if rem != 0 {
                size = size
                    .checked_add(max_align - rem)
                    .ok_or_else(|| "Tuple ABI layout trailing padding overflow".to_string())?;
            }
            AbiType::Struct {
                fields,
                size,
                align: max_align,
            }
        }
        Some(HirType::Null) => AbiType::Void,
        Some(HirType::Unknown) => {
            return Err("Cannot lower unresolved HirType::Unknown to C ABI type".to_string());
        }
        _ => AbiType::Pointer,
    })
}

#[derive(Clone, Debug)]
pub struct TryContext {
    pub catch_coop_label: String,
    pub catch_body_label: String,
    pub catch_err_slot: i32,
    pub defer_mark: usize,
    pub scope_mark: usize,
    pub tracked_mark: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EhOwnedLocal {
    pub slot: i32,
    pub release_sym: &'static str,
}

#[derive(Clone, Debug)]
pub struct EhLandingPadJob {
    pub label: String,
    pub kind: MachineEhKind,
    pub defers: Vec<HirStmt>,
    pub owned_locals: Vec<EhOwnedLocal>,
    pub tracked_scope_ids: Vec<i64>,
    pub catch_body_label: Option<String>,
    pub catch_err_slot: Option<i32>,
}

/// Lowering context for a single function.
pub struct FunctionLoweringContext<'a> {
    pub func: &'a mut MachineFunction,
    pub module: &'a mut NativeModule,
    pub target: &'a TargetDescriptor,
    pub call_conv: Box<dyn CallingConvention>,
    pub local_vars: HashMap<String, (i32, Option<HirType>)>, // (stack_offset, type)
    /// Local variables holding heap-backed arbitrary-precision `BigInt` handles.
    pub bigint_vars: std::collections::HashSet<String>,
    /// Block-scope stack for shadowing: declarations are recorded in the
    /// innermost scope and the outer binding is restored when the block exits.
    pub var_scopes: Vec<HashMap<String, (i32, Option<HirType>)>>,
    /// Per-scope declaration order so cleanup drops locals in deterministic LIFO order.
    pub var_scope_order: Vec<Vec<String>>,
    pub loop_stack: Vec<LoopContext>,
    /// Active catch destinations and their defer/scope/tracked-scope boundaries,
    /// innermost first.
    pub try_stack: Vec<TryContext>,
    pub defer_stack: Vec<HirStmt>,
    pub defer_ids: Vec<u64>,
    pub next_defer_id: u64,
    /// Depth of in-progress `emit_defers_since` / `run_defers_down_to`. While
    /// non-zero, Block post-stmt cooperative exception checks are suppressed:
    /// defer bodies often run after `aot_throw_exception` already set the
    /// flag, and a nested check would re-emit the same pending defers
    /// (Darwin / Adesh NJIT `NNT2T1CM` double-inner-defer).
    pub emitting_defers: usize,
    pub in_catch_depth: usize,
    pub in_eh_landing_pad: bool,
    pub eh_landing_pad_jobs: Vec<EhLandingPadJob>,
    /// Shared cold blocks that throw a message, by exception-handling state.
    pub cold_error_labels: HashMap<(String, Option<String>), String>,
    /// Blocks to move behind the function's normal code.
    pub cold_blocks: HashSet<u32>,
    /// Variables a promoted loop keeps in registers: a handler reads the slot,
    /// so errors raised inside the loop store them back first.
    pub promoted_slots: Vec<(i32, VirtualRegister)>,
    /// Declared types of integers local to a promoted loop.
    pub promoted_types: HashMap<String, HirType>,
    pub eh_pad_cache: HashMap<(u8, Vec<u64>, Vec<EhOwnedLocal>, Vec<i64>, Option<String>), String>,
    pub eh_pad_counter: u32,
    pub current_stack_offset: i32,
    pub current_block_id: u32,
    pub label_counter: u32,
    pub func_ret_type: Option<HirType>,
    pub sret_slot: Option<i32>,
    pub fn_signatures: HashMap<String, (Vec<HirType>, Option<HirType>)>,
    pub variant_tags: HashMap<String, (i64, bool)>,
    /// Constructs the native backend cannot lower correctly. Shared with
    /// nested function lowering so one compile reports every problem.
    pub diagnostics: Diagnostics,
    /// Locals of the enclosing function(s) when lowering a lambda or nested `fn`.
    pub enclosing_locals: HashSet<String>,
    /// Offsets in closure environment for captured variables.
    pub captured_vars: HashMap<String, i32>,
    /// Declared/inferred types of captured variables, keyed like `captured_vars`.
    pub captured_var_types: HashMap<String, HirType>,
    /// Stack slot containing closure env pointer (if in a closure).
    pub closure_env_slot: Option<i32>,
    /// True while lowering a lambda body. Lambda values are always invoked
    /// indirectly through the closure pointer, and indirect call sites read
    /// the integer return register (RAX), so a float return placed in XMM0
    /// would be silently unreadable.
    pub is_lambda_body: bool,
    /// Module aliases for imported namespaces.
    pub module_aliases: HashSet<String>,
    /// Parameter names of the currently lowered function.
    pub param_names: HashSet<String>,
    /// Functions whose last parameter is a rest parameter (`...name`), mapped
    /// to their fixed (non-rest) parameter count. Call sites pack extra
    /// arguments into a rest array so the callee ABI matches.
    pub rest_functions: HashMap<String, usize>,
    /// Phase 18: foreign (`extern`) callees → declared parameter types.
    /// Call sites marshal C-ABI args (cstr / scalars) instead of Adesh handles.
    pub foreign_param_types: HashMap<String, Vec<HirType>>,
    /// Phase 18: foreign callees declared with C-style `...`.
    pub foreign_variadic: HashSet<String>,
    /// Phase 18: POD struct layouts (name → fields with bit offsets) for ≤16-byte
    /// SysV aggregate returns. ≤8 bytes stay packed in one GPR; 9–16 bytes are
    /// spilled to a stack buffer and locals hold a pointer to that buffer.
    pub pod_layouts: HashMap<String, PodLayout>,
    pub scope: std::rc::Rc<ModuleScope>,
    /// Identifiers known to hold spawned OS thread handles.
    pub thread_handles: HashSet<String>,
    /// Phase 18: locals declared with `atomic let` (stack slots for lock RMW).
    pub atomic_locals: HashSet<String>,
    /// Native 128-bit integer register pairs (`lo_vreg -> hi_vreg`) for
    /// `i128` / `u128` values lowered without truncation.
    pub i128_pairs: HashMap<VirtualRegister, VirtualRegister>,
    /// Non-escaping local arrays stack-allocated as contiguous raw `i64` buffers.
    /// Maps each to its element count, which bounds every access.
    pub unboxed_raw_arrays: HashMap<String, usize>,
    /// Compile-time ids of active `adesh_rt_scope_enter` frames (innermost last).
    /// Kept in lockstep with `var_scopes` after the function root scope is entered.
    pub tracked_scope_stack: Vec<i64>,
    /// Monotonic generator for compile-time tracked scope ids within one function.
    pub next_tracked_scope_id: i64,
    /// `(block id, first, end)` instruction ranges holding emitted scope enter/exit
    /// call sequences, so they can be removed from functions that never allocate.
    pub scope_call_ranges: Vec<(u32, usize, usize)>,
    /// Variables in the current function that may escape the defining frame
    /// (returned, captured by a lambda, stored in a global/field/collection,
    /// passed to a call, or thrown).
    pub escaping_vars: HashSet<String>,
    /// Locals captured by a nested lambda/IIFE and mutated somewhere in the
    /// capture chain. Stored as 1-element heap arrays so assignments inside
    /// the closure are visible to the enclosing frame (and vice versa).
    pub boxed_vars: HashSet<String>,
    /// True only while lowering the top-level initializer of a non-escaping `let`.
    pub current_let_non_escaping: bool,
    /// While lowering a `match`: (raw scrutinee vreg, boxed handle vreg) used
    /// by literal patterns so typed scalar scrutinees (raw words) compare by
    /// value instead of being misread as handle ids.
    pub match_scrutinee_handle: Option<(VirtualRegister, VirtualRegister)>,
    pub match_scrutinee_enum: Option<String>,
    /// Phase 20.3: Stack slot holding `*mut CoroFrameHeader` when lowering a
    /// coroutine poll state machine (`__coro_poll_<name>`).
    pub coro_frame_slot: Option<i32>,
    /// Phase 20.3: Stack slot holding `waker_handle: u64` inside `__coro_poll_<name>`.
    pub coro_waker_slot: Option<i32>,
    /// Phase 20.3: Live coroutine locals mapped to `(stack_slot_off, heap_frame_off)`.
    pub coro_live_slots: HashMap<String, (i32, i32)>,
    /// Phase 20.3: Deterministic order of live coroutine locals for spill/reload.
    pub coro_live_ordered: Vec<(String, i32, i32)>,
    /// Phase 20.3: Next suspension state discriminator (`1..=N`).
    pub coro_next_state: i64,
    /// Phase 20.3: Emitted `(state_id, resume_block_label)` dispatch entries.
    pub coro_resume_targets: Vec<(i64, String)>,
}

/// Native precompiled standard library modules (`libadesh_std.adob`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeStdlibModule {
    Io,
    String,
    Collections,
    Math,
    Cmath,
    Time,
    Fs,
    Path,
    Async,
    Sync,
    Channel,
    Thread,
    Net,
    NetDns,
    CryptoTls,
    Http,
    WebSocket,
    NetDiagnostics,
    Url,
    Atp,
    Json,
    Regex,
    Random,
    Encoding,
    Env,
    Process,
    Compression,
    Crypto,
    System,
    Parallel,
    Simd,
}

fn stdlib_module_init_symbol(m: NativeStdlibModule) -> Option<&'static str> {
    match m {
        NativeStdlibModule::Net => Some("adesh_std_net_module"),
        NativeStdlibModule::NetDns => Some("adesh_std_dns_module"),
        NativeStdlibModule::CryptoTls => Some("adesh_std_tls_module"),
        NativeStdlibModule::Http => Some("adesh_std_http_module"),
        NativeStdlibModule::WebSocket => Some("adesh_std_ws_module"),
        NativeStdlibModule::Url => Some("adesh_std_url_module"),
        NativeStdlibModule::Atp => Some("adesh_std_atp_module"),
        // Interpreter-virtual namespaces backed by create_stdlib() NativeFn
        // objects (Collections-instance style dispatch via aot_call_method).
        NativeStdlibModule::Math => Some("adesh_std_math_module"),
        NativeStdlibModule::Cmath => Some("adesh_std_cmath_module"),
        NativeStdlibModule::Json => Some("adesh_std_json_module"),
        NativeStdlibModule::Regex => Some("adesh_std_regex_module"),
        NativeStdlibModule::Random => Some("adesh_std_random_module"),
        NativeStdlibModule::Encoding => Some("adesh_std_encoding_module"),
        NativeStdlibModule::Compression => Some("adesh_std_compression_module"),
        NativeStdlibModule::Crypto => Some("adesh_std_crypto_module"),
        NativeStdlibModule::Fs => Some("adesh_std_fs_module"),
        NativeStdlibModule::Thread => Some("adesh_std_thread_module"),
        NativeStdlibModule::Collections => Some("adesh_std_collections_module"),
        NativeStdlibModule::Io => Some("adesh_std_io_module"),
        NativeStdlibModule::Path => Some("adesh_std_path_module"),
        NativeStdlibModule::Env => Some("adesh_std_env_module"),
        NativeStdlibModule::Process => Some("adesh_std_process_module"),
        NativeStdlibModule::Time => Some("adesh_std_time_module"),
        NativeStdlibModule::Parallel => Some("adesh_std_parallel_module"),
        NativeStdlibModule::Simd => Some("adesh_std_simd_module"),
        _ => None,
    }
}

/// Module initializers that are emitted by the standalone native runtime
/// stdlib ABI.  The remaining initializers are compiler/JIT-side NativeFn
/// bridges and must never be selected by AOT lowering as a fallback for an
/// unsupported method.
fn aot_runtime_module_init_symbol(m: NativeStdlibModule) -> Option<&'static str> {
    match m {
        NativeStdlibModule::Net => Some("adesh_std_net_module"),
        NativeStdlibModule::NetDns => Some("adesh_std_dns_module"),
        NativeStdlibModule::CryptoTls => Some("adesh_std_tls_module"),
        NativeStdlibModule::Http => Some("adesh_std_http_module"),
        NativeStdlibModule::WebSocket => Some("adesh_std_ws_module"),
        NativeStdlibModule::Url => Some("adesh_std_url_module"),
        NativeStdlibModule::Atp => Some("adesh_std_atp_module"),
        _ => None,
    }
}

/// Modules whose methods are NativeFn objects stored in `AOT_COLLECTION_INSTANCES`.
/// Their call results must stay boxed handles (floats/ints would be corrupted by
/// unbox→rewrap without precise type info).
fn stdlib_module_keeps_boxed_results(m: NativeStdlibModule) -> bool {
    matches!(
        m,
        NativeStdlibModule::Math
            | NativeStdlibModule::Cmath
            | NativeStdlibModule::Json
            | NativeStdlibModule::Regex
            | NativeStdlibModule::Random
            | NativeStdlibModule::Encoding
            | NativeStdlibModule::Compression
            | NativeStdlibModule::Crypto
            | NativeStdlibModule::Fs
            | NativeStdlibModule::Thread
            | NativeStdlibModule::Collections
            | NativeStdlibModule::Io
            | NativeStdlibModule::Parallel
            | NativeStdlibModule::Simd
    )
}

/// `.adesh`-backed stdlib modules that must be inlined into HIR (class APIs),
/// matching interpreter / Cranelift `include_str!` loading.
fn embedded_stdlib_adesh(m: NativeStdlibModule) -> Option<(&'static str, &'static str)> {
    match m {
        // Path / Time / Io / Env / Process use C ABI Specs and/or NativeFn
        // module objects (`adesh_std_*_module`). Inlining `.adesh` class sources
        // here made namespace calls emit bare imports / JIT-only helpers and
        // broke Phase 19.7 AOT links (and Env→Path.new after Path stopped
        // embedding). Class-heavy APIs can still be pulled in via file imports.
        NativeStdlibModule::System => {
            Some(("std:System", include_str!("../../stdlib/System.adesh")))
        }
        _ => None,
    }
}

fn is_builtin_net_or_url_class(cls_name: &str) -> bool {
    matches!(
        cls_name,
        "URL"
            | "URL.URL"
            | "URLBuilder"
            | "URL.URLBuilder"
            | "URLPattern"
            | "URL.URLPattern"
            | "URLTemplate"
            | "URL.URLTemplate"
            | "URLSecurityPolicy"
            | "URL.URLSecurityPolicy"
            | "DataURL"
            | "URL.DataURL"
            | "URLView"
            | "URL.URLView"
            | "URLSearchParams"
            | "URL.URLSearchParams"
            | "IPAddress"
            | "Net.IPAddress"
            | "CidrBlock"
            | "Net.CidrBlock"
            | "SocketAddress"
            | "Net.SocketAddress"
            | "NetworkPolicy"
            | "Net.NetworkPolicy"
            | "TcpListener"
            | "Net.TcpListener"
            | "TcpStream"
            | "Net.TcpStream"
            | "UdpSocket"
            | "Net.UdpSocket"
            | "SecurityPolicy"
            | "TLS.SecurityPolicy"
            | "TrustStore"
            | "TLS.TrustStore"
            | "HttpClient"
            | "HTTP.Client"
            | "HTTP.HttpClient"
            | "ClientBuilder"
            | "AsyncClient"
            | "AsyncClientBuilder"
            | "HTTP.ClientBuilder"
            | "HttpRouter"
            | "Router"
            | "HTTP.Router"
            | "HTTP.HttpRouter"
            | "HttpServer"
            | "HTTP.Server"
            | "HTTP.HttpServer"
            | "TestClient"
            | "HTTP.TestClient"
            | "MockClient"
            | "HTTP.MockClient"
            | "CookieJar"
            | "HTTP.CookieJar"
            | "ResponseCache"
            | "HTTP.ResponseCache"
            | "RateLimiter"
            | "HTTP.RateLimiter"
            | "CircuitBreaker"
            | "HTTP.CircuitBreaker"
            | "LoadBalancer"
            | "HTTP.LoadBalancer"
            | "WebSocketServer"
            | "WebSocket.Server"
            | "WebSocket.WebSocketServer"
            | "WebSocketConnection"
            | "WebSocket.WebSocketConnection"
            | "ClientConfig"
            | "WebSocket.ClientConfig"
            | "ServerConfig"
            | "WebSocket.ServerConfig"
            | "RoomRegistry"
            | "WebSocket.RoomRegistry"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StdlibArgKind {
    Handle,
    Int,
    Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StdlibRetKind {
    Int,
    Bool,
    Float,
    String,
    Any,
    ArrayString,
    FutureInt,
    FutureString,
    FutureAny,
}

#[derive(Debug, Clone, Copy)]
struct StdlibCallSpec {
    symbol: &'static str,
    args: &'static [StdlibArgKind],
    ret: StdlibRetKind,
}

fn classify_stdlib_module(path: &str) -> Result<Option<NativeStdlibModule>, String> {
    let (has_std_prefix, raw) = if let Some(rest) = path.strip_prefix("std:") {
        (true, rest)
    } else if let Some(rest) = path.strip_prefix("std::") {
        (true, rest)
    } else {
        (false, path)
    };
    let lower = raw.to_ascii_lowercase();
    let matched = match lower.as_str() {
        "io" if has_std_prefix || path == "IO" || path == "io" => Some(NativeStdlibModule::Io),
        "string" if has_std_prefix || path == "String" => Some(NativeStdlibModule::String),
        "collections" if has_std_prefix || path == "Collections" || path == "collections" => {
            Some(NativeStdlibModule::Collections)
        }
        "math" if has_std_prefix || path == "Math" || path == "math" => {
            Some(NativeStdlibModule::Math)
        }
        "simd" if has_std_prefix || path == "Simd" || path == "simd" => {
            Some(NativeStdlibModule::Simd)
        }
        "cmath" if has_std_prefix || path == "cmath" => Some(NativeStdlibModule::Cmath),
        "time" if has_std_prefix || path == "Time" || path == "time" => {
            Some(NativeStdlibModule::Time)
        }
        "fs" if has_std_prefix || path == "fs" || path == "FS" => Some(NativeStdlibModule::Fs),
        "path" if has_std_prefix || path == "Path" || path == "path" => {
            Some(NativeStdlibModule::Path)
        }
        "async" if has_std_prefix || path == "Async" => Some(NativeStdlibModule::Async),
        "sync" if has_std_prefix || path == "Sync" => Some(NativeStdlibModule::Sync),
        "channel" if has_std_prefix || path == "Channel" => Some(NativeStdlibModule::Channel),
        "thread" | "concurrency"
            if has_std_prefix
                || matches!(
                    path,
                    "thread"
                        | "Thread"
                        | "std:thread"
                        | "std:Thread"
                        | "concurrency"
                        | "std:concurrency"
                ) =>
        {
            Some(NativeStdlibModule::Thread)
        }
        "net" if has_std_prefix || path == "Net" || path == "net" => Some(NativeStdlibModule::Net),
        "dns" if path == "DNS" || path == "dns" => Some(NativeStdlibModule::NetDns),
        "net:dns" | "net::dns" if has_std_prefix => Some(NativeStdlibModule::NetDns),
        "net:diagnostics" | "net::diagnostics" if has_std_prefix => {
            Some(NativeStdlibModule::NetDiagnostics)
        }
        "tls" if path == "TLS" || path == "tls" => Some(NativeStdlibModule::CryptoTls),
        "crypto:tls" | "crypto::tls" if has_std_prefix => Some(NativeStdlibModule::CryptoTls),
        "http" if has_std_prefix || path == "Http" || path == "HTTP" || path == "http" => {
            Some(NativeStdlibModule::Http)
        }
        "websocket" if has_std_prefix || path == "WebSocket" || path == "websocket" => {
            Some(NativeStdlibModule::WebSocket)
        }
        "url" if has_std_prefix || path == "URL" || path == "Url" || path == "url" => {
            Some(NativeStdlibModule::Url)
        }
        "atp" if has_std_prefix || matches!(path, "atp" | "ATP" | "Atp") => {
            Some(NativeStdlibModule::Atp)
        }
        "json" if has_std_prefix || path == "JSON" || path == "json" => {
            Some(NativeStdlibModule::Json)
        }
        "regex" if has_std_prefix || path == "Regex" || path == "regex" => {
            Some(NativeStdlibModule::Regex)
        }
        "random" if has_std_prefix || path == "Random" || path == "random" => {
            Some(NativeStdlibModule::Random)
        }
        "encoding" if has_std_prefix || path == "Encoding" || path == "encoding" => {
            Some(NativeStdlibModule::Encoding)
        }
        "env" if has_std_prefix || path == "Env" || path == "env" => Some(NativeStdlibModule::Env),
        "process" if has_std_prefix || path == "Process" || path == "process" => {
            Some(NativeStdlibModule::Process)
        }
        "compression" if has_std_prefix || path == "Compression" || path == "compression" => {
            Some(NativeStdlibModule::Compression)
        }
        "crypto" if has_std_prefix || path == "Crypto" || path == "crypto" => {
            Some(NativeStdlibModule::Crypto)
        }
        "system" if has_std_prefix || path == "System" || path == "system" => {
            Some(NativeStdlibModule::System)
        }
        "parallel" if has_std_prefix || path == "Parallel" || path == "parallel" => {
            Some(NativeStdlibModule::Parallel)
        }
        _ => None,
    };
    if matched.is_some() {
        return Ok(matched);
    }
    if has_std_prefix {
        return Err(format!(
            "standard library module \"{path}\" is not supported in the native stdlib archive \
             (supported native modules: std:io, std:string, std:collections, std:math, std:cmath, std:time, std:fs, std:path, std:async, std:sync, std:channel, std:net, std:net:dns, std:net:diagnostics, std:crypto:tls, std:http, std:websocket, std:url, std:atp, std:json, std:regex, std:random, std:encoding, std:env, std:process, std:thread)"
        ));
    }
    Ok(None)
}

fn stdlib_call_spec(
    module: NativeStdlibModule,
    method: &str,
    arg0_is_float: Option<bool>,
) -> Option<StdlibCallSpec> {
    use StdlibArgKind::{Float, Handle, Int};
    use StdlibRetKind as R;
    match (module, method) {
        // std::io
        (NativeStdlibModule::Io, "print") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_print",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Io, "println") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_println",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Io, "eprint") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_eprint",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Io, "eprintln") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_eprintln",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Io, "flush") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_flush",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Io, "flush_err" | "flushErr") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_flush_err",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Io, "read_line" | "readLine") => Some(StdlibCallSpec {
            symbol: "adesh_std_io_read_line",
            args: &[],
            ret: R::String,
        }),
        // std::string
        (NativeStdlibModule::String, "from_cstr") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_from_cstr",
            args: &[Int],
            ret: R::String,
        }),
        (NativeStdlibModule::String, "concat") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_concat",
            args: &[Handle, Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::String, "len") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_len",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::String, "eq") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_eq",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::String, "compare") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_compare",
            args: &[Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::String, "slice") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_slice",
            args: &[Handle, Int, Int],
            ret: R::String,
        }),
        (NativeStdlibModule::String, "char_at" | "charAt") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_char_at",
            args: &[Handle, Int],
            ret: R::String,
        }),
        (NativeStdlibModule::String, "contains") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_contains",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::String, "index_of" | "indexOf") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_index_of",
            args: &[Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::String, "to_string" | "toString") => Some(StdlibCallSpec {
            symbol: "adesh_std_str_to_string",
            args: &[Handle],
            ret: R::String,
        }),
        // std::collections
        (NativeStdlibModule::Collections, "vec_new") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_vec_new",
            args: &[],
            ret: R::Any,
        }),
        (NativeStdlibModule::Collections, "vec_push") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_vec_push",
            args: &[Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Collections, "vec_pop") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_vec_pop",
            args: &[Handle],
            ret: R::Any,
        }),
        (NativeStdlibModule::Collections, "vec_get") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_vec_get",
            args: &[Handle, Int],
            ret: R::Any,
        }),
        (NativeStdlibModule::Collections, "vec_set") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_vec_set",
            args: &[Handle, Int, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Collections, "len") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_len",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Collections, "contains") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_contains",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Collections, "map_new") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_map_new",
            args: &[],
            ret: R::Any,
        }),
        (NativeStdlibModule::Collections, "map_set") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_map_set",
            args: &[Handle, Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Collections, "map_get") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_map_get",
            args: &[Handle, Handle],
            ret: R::Any,
        }),
        (NativeStdlibModule::Collections, "map_remove") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_map_remove",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Collections, "set_new") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_set_new",
            args: &[],
            ret: R::Any,
        }),
        (NativeStdlibModule::Collections, "set_add") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_set_add",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Collections, "set_remove") => Some(StdlibCallSpec {
            symbol: "adesh_std_col_set_remove",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        // std::math
        (NativeStdlibModule::Math, "abs_i64") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_abs_i64",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Math, "min_i64" | "min") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_min_i64",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Math, "max_i64" | "max") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_max_i64",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Math, "clamp_i64" | "clamp") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_clamp_i64",
            args: &[Int, Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Math, "abs") => {
            if arg0_is_float == Some(false) {
                Some(StdlibCallSpec {
                    symbol: "adesh_std_math_abs_i64",
                    args: &[Int],
                    ret: R::Int,
                })
            } else {
                Some(StdlibCallSpec {
                    symbol: "adesh_std_math_fabs",
                    args: &[Float],
                    ret: R::Float,
                })
            }
        }
        (NativeStdlibModule::Math, "sin") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_sin",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "cos") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_cos",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "tan") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_tan",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "asin") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_asin",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "acos") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_acos",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "atan") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_atan",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "sqrt") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_sqrt",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "exp") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_exp",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "ln" | "log") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_ln",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "log10") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_log10",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "fabs") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_fabs",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "floor") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_floor",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "ceil") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_ceil",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "round") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_round",
            args: &[Float],
            ret: R::Float,
        }),
        (NativeStdlibModule::Math, "pow") => Some(StdlibCallSpec {
            symbol: "adesh_std_math_pow",
            args: &[Float, Float],
            ret: R::Float,
        }),
        // std::time
        (NativeStdlibModule::Time, "clock") => Some(StdlibCallSpec {
            symbol: "adesh_std_time_clock",
            args: &[],
            ret: R::Float,
        }),
        (NativeStdlibModule::Time, "now_ms" | "now" | "epochMillis" | "epoch") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_time_now_ms",
                args: &[],
                ret: R::Int,
            })
        }
        // std::fs
        (NativeStdlibModule::Fs, "read" | "read_text" | "readText") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_read",
            args: &[Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::Fs, "write" | "write_text" | "writeText") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_write",
            args: &[Handle, Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Fs, "exists") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_exists",
            args: &[Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Fs, "is_file" | "isFile") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_is_file",
            args: &[Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Fs, "is_dir" | "isDir") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_is_dir",
            args: &[Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Fs, "mkdir") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_mkdir",
            args: &[Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Fs, "delete" | "remove") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_delete",
            args: &[Handle],
            ret: R::Bool,
        }),
        (NativeStdlibModule::Fs, "readdir" | "read_dir" | "readDir") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_readdir",
            args: &[Handle],
            ret: R::ArrayString,
        }),
        (NativeStdlibModule::Fs, "file_size" | "fileSize") => Some(StdlibCallSpec {
            symbol: "adesh_std_fs_file_size",
            args: &[Handle],
            ret: R::Int,
        }),
        // std::path
        (NativeStdlibModule::Path, "join") => Some(StdlibCallSpec {
            symbol: "adesh_std_path_join",
            args: &[Handle, Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::Path, "basename") => Some(StdlibCallSpec {
            symbol: "adesh_std_path_basename",
            args: &[Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::Path, "dirname") => Some(StdlibCallSpec {
            symbol: "adesh_std_path_dirname",
            args: &[Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::Path, "extname") => Some(StdlibCallSpec {
            symbol: "adesh_std_path_extname",
            args: &[Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::Path, "normalize") => Some(StdlibCallSpec {
            symbol: "adesh_std_path_normalize",
            args: &[Handle],
            ret: R::String,
        }),
        // std::time async helpers
        (NativeStdlibModule::Time, "sleep_async" | "sleepAsync" | "sleep_ms" | "sleepMs") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_sleep_ms",
                args: &[Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Time, "timeout_ms" | "timeoutMs") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_timeout_ms",
            args: &[Int, Int],
            ret: R::FutureInt,
        }),
        // Phase 20: std::async
        (NativeStdlibModule::Async, "sleep_ms" | "sleepMs" | "sleep") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_sleep_ms",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Async, "yield_now" | "yieldNow") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_yield_now",
            args: &[],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Async, "timeout_ms" | "timeoutMs" | "timeout") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_timeout_ms",
                args: &[Int, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Async, "spawn") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_spawn",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Async, "block_on" | "blockOn") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_block_on",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "ready") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_ready",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Async, "cancel_token_new" | "cancelTokenNew") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_cancel_token_new",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Async, "cancel_token_child" | "cancelTokenChild") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_cancel_token_child",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Async, "cancel_token_cancel" | "cancelTokenCancel") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_cancel_token_cancel",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Async, "cancel_token_is_cancelled" | "cancelTokenIsCancelled") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_cancel_token_is_cancelled",
                args: &[Int],
                ret: R::Bool,
            })
        }
        (NativeStdlibModule::Async, "cancel_token_drop" | "cancelTokenDrop") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_async_cancel_token_drop",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Async, "scope_new" | "scopeNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_scope_new",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "scope_spawn" | "scopeSpawn") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_scope_spawn",
            args: &[Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Async, "scope_cancel" | "scopeCancel") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_scope_cancel",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "scope_join_all" | "scopeJoinAll") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_scope_join_all",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Async, "scope_drop" | "scopeDrop") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_scope_drop",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "task_id" | "taskId") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_task_id",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "task_local_set" | "taskLocalSet") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_task_local_set",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "task_local_get" | "taskLocalGet") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_task_local_get",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "stats_spawned" | "statsSpawned") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_stats_spawned",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "stats_completed" | "statsCompleted") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_stats_completed",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "stats_polls" | "statsPolls") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_stats_polls",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Async, "stats_print" | "statsPrint") => Some(StdlibCallSpec {
            symbol: "adesh_std_async_stats_print",
            args: &[],
            ret: R::Int,
        }),
        // Phase 20: std::sync
        (NativeStdlibModule::Sync, "mutex_new" | "mutexNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_mutex_new",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "mutex_lock" | "mutexLock") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_mutex_lock",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Sync, "mutex_unlock" | "mutexUnlock") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_mutex_unlock",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "mutex_drop" | "mutexDrop") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_mutex_drop",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "semaphore_new" | "semaphoreNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_semaphore_new",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "semaphore_acquire" | "semaphoreAcquire") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_sync_semaphore_acquire",
                args: &[Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Sync, "semaphore_release" | "semaphoreRelease") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_sync_semaphore_release",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Sync, "semaphore_drop" | "semaphoreDrop") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_semaphore_drop",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "notify_new" | "notifyNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_notify_new",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "notify_one" | "notifyOne") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_notify_one",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "notify_all" | "notifyAll") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_notify_all",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Sync, "notify_wait" | "notifyWait") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_notify_wait",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Sync, "notify_drop" | "notifyDrop") => Some(StdlibCallSpec {
            symbol: "adesh_std_sync_notify_drop",
            args: &[Int],
            ret: R::Int,
        }),
        // Phase 20: std::channel
        (NativeStdlibModule::Channel, "bounded") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_bounded",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Channel, "send") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_send",
            args: &[Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Channel, "try_send" | "trySend") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_try_send",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Channel, "recv") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_recv",
            args: &[Int],
            ret: R::FutureAny,
        }),
        (NativeStdlibModule::Channel, "try_recv" | "tryRecv") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_try_recv",
            args: &[Int],
            ret: R::Any,
        }),
        (NativeStdlibModule::Channel, "close") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Channel, "drop") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_drop",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Channel, "oneshot") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_oneshot",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Channel, "oneshot_send" | "oneshotSend") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_oneshot_send",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Channel, "oneshot_recv" | "oneshotRecv") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_oneshot_recv",
            args: &[Int],
            ret: R::FutureAny,
        }),
        (NativeStdlibModule::Channel, "oneshot_drop" | "oneshotDrop") => Some(StdlibCallSpec {
            symbol: "adesh_std_channel_oneshot_drop",
            args: &[Int],
            ret: R::Int,
        }),
        // Phase 20: std::net
        (NativeStdlibModule::Net, "tcp_listen" | "tcpListen") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_listen",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "tcp_local_port" | "tcpLocalPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_local_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "tcp_accept" | "tcpAccept") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_accept",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "tcp_connect" | "tcpConnect") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_connect",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "tcp_write" | "tcpWrite") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_write",
            args: &[Int, Handle],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "tcp_read" | "tcpRead") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_read",
            args: &[Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::Net, "tcp_close" | "tcpClose") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "udp_bind" | "udpBind") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_bind",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "udp_local_port" | "udpLocalPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_local_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "udp_send" | "udpSend" | "udp_send_loopback") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_udp_send",
                args: &[Int, Int, Handle],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Net, "udp_recv_len" | "udpRecvLen") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_recv_len",
            args: &[Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "udp_close" | "udpClose") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_close",
            args: &[Int],
            ret: R::Int,
        }),
        // Phase 21: std:net extended TCP/UDP/error API
        (NativeStdlibModule::Net, "last_error" | "lastError") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_last_error",
            args: &[],
            ret: R::String,
        }),
        (NativeStdlibModule::Net, "clear_error" | "clearError") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_clear_error",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "tcp_connect_addr" | "tcpConnectAddr") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_connect_addr",
            args: &[Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "tcp_listen_addr" | "tcpListenAddr") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_listen_addr",
            args: &[Handle, Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "tcp_server_port" | "tcpServerPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_server_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "tcp_accept_timeout" | "tcpAcceptTimeout") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_tcp_accept_timeout",
                args: &[Int, Int, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Net, "tcp_read_timeout" | "tcpReadTimeout") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_read_timeout",
            args: &[Int, Int, Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::Net, "tcp_write_timeout" | "tcpWriteTimeout") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_tcp_write_timeout",
                args: &[Int, Handle, Int, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Net, "tcp_set_nodelay" | "tcpSetNodelay") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_set_nodelay",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "tcp_peer_addr" | "tcpPeerAddr") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_peer_addr",
            args: &[Int],
            ret: R::String,
        }),
        (NativeStdlibModule::Net, "tcp_local_addr" | "tcpLocalAddr") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_local_addr",
            args: &[Int],
            ret: R::String,
        }),
        (NativeStdlibModule::Net, "tcp_shutdown" | "tcpShutdown") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_tcp_shutdown",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "tcp_server_shutdown" | "tcpServerShutdown") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_tcp_server_shutdown",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Net, "udp_bind_addr" | "udpBindAddr") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_bind_addr",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "udp_ep_port" | "udpEpPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_ep_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Net, "udp_send_to" | "udpSendTo") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_send_to",
            args: &[Int, Handle, Handle],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Net, "udp_recv_from" | "udpRecvFrom") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_recv_from",
            args: &[Int, Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::Net, "udp_set_broadcast" | "udpSetBroadcast") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_udp_set_broadcast",
                args: &[Int, Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Net, "udp_ep_close" | "udpEpClose") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_udp_ep_close",
            args: &[Int],
            ret: R::Int,
        }),
        // Phase 21: std:net:dns
        (NativeStdlibModule::NetDns, "lookup") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_lookup",
            args: &[Handle],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::NetDns, "lookup_timeout" | "lookupTimeout") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_lookup_timeout",
            args: &[Handle, Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::NetDns, "lookup_v4" | "lookupV4") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_lookup_v4",
            args: &[Handle],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::NetDns, "lookup_v6" | "lookupV6") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_lookup_v6",
            args: &[Handle],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::NetDns, "validate_hostname" | "validateHostname") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_dns_validate_hostname",
                args: &[Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDns, "cache_len" | "cacheLen") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_cache_len",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDns, "cache_invalidate" | "cacheInvalidate") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_dns_cache_invalidate",
                args: &[Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDns, "cache_clear" | "cacheClear") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_cache_clear",
            args: &[],
            ret: R::Int,
        }),
        // Phase 21: std:crypto:tls
        (NativeStdlibModule::CryptoTls, "client_config_new" | "clientConfigNew") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_client_config_new",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::CryptoTls, "client_config_add_ca_pem" | "clientConfigAddCaPem") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_client_config_add_ca_pem",
                args: &[Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::CryptoTls, "client_config_add_ca_file" | "clientConfigAddCaFile") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_client_config_add_ca_file",
                args: &[Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::CryptoTls, "client_config_set_alpn" | "clientConfigSetAlpn") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_client_config_set_alpn",
                args: &[Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::CryptoTls, "client_config_set_timeout" | "clientConfigSetTimeout") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_client_config_set_timeout",
                args: &[Int, Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::CryptoTls, "client_config_drop" | "clientConfigDrop") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_client_config_drop",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::CryptoTls, "connect") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_connect",
            args: &[Handle, Int, Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::CryptoTls, "write") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_write",
            args: &[Int, Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::CryptoTls, "read") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_read",
            args: &[Int, Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::CryptoTls, "alpn_protocol" | "alpnProtocol") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_alpn_protocol",
            args: &[Int],
            ret: R::String,
        }),
        (NativeStdlibModule::CryptoTls, "protocol_version" | "protocolVersion") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_protocol_version",
                args: &[Int],
                ret: R::String,
            })
        }
        (NativeStdlibModule::CryptoTls, "shutdown") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_shutdown",
            args: &[Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::CryptoTls, "close") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::CryptoTls, "listen_pem" | "listenPem") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_listen_pem",
            args: &[Handle, Handle, Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::CryptoTls, "listen_files" | "listenFiles") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_listen_files",
            args: &[Handle, Handle, Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::CryptoTls, "listener_port" | "listenerPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_listener_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::CryptoTls, "accept") => Some(StdlibCallSpec {
            symbol: "adesh_std_tls_accept",
            args: &[Int, Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::CryptoTls, "listener_close" | "listenerClose") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_listener_close",
                args: &[Int],
                ret: R::Int,
            })
        }
        // Phase 21: std:http (HTTP/1.1 + HTTP/2)
        (NativeStdlibModule::Http, "client_new" | "clientNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_client_new",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "client_with_ca_pem" | "clientWithCaPem") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_client_with_ca_pem",
                args: &[Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "client_with_ca_file" | "clientWithCaFile") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_client_with_ca_file",
                args: &[Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "client_configured" | "clientConfigured") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_client_configured",
                args: &[Int, Int, Int, Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "client_pool_idle" | "clientPoolIdle") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_client_pool_idle",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "client_pool_active" | "clientPoolActive") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_client_pool_active",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "client_pool_cleanup" | "clientPoolCleanup") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_client_pool_cleanup",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "client_close" | "clientClose") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_client_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_new" | "requestNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_new",
            args: &[Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_header" | "requestHeader") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_header",
            args: &[Int, Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_query" | "requestQuery") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_query",
            args: &[Int, Handle, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_body" | "requestBody") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_body",
            args: &[Int, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_json" | "requestJson") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_json",
            args: &[Int, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_timeout" | "requestTimeout") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_timeout",
            args: &[Int, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "request_send" | "requestSend") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_request_send",
            args: &[Int, Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "request_send_streaming" | "requestSendStreaming") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_request_send_streaming",
                args: &[Int, Int, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Http, "request_send_chunked" | "requestSendChunked") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_request_send_chunked",
                args: &[Int, Int, Handle, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Http, "get") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_get",
            args: &[Handle],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "post") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_post",
            args: &[Handle, Handle],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "post_json" | "postJson") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_post_json",
            args: &[Handle, Handle],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "response_status" | "responseStatus") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_response_status",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "response_body" | "responseBody") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_response_body",
            args: &[Int],
            ret: R::String,
        }),
        (NativeStdlibModule::Http, "response_header" | "responseHeader") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_response_header",
            args: &[Int, Handle],
            ret: R::String,
        }),
        (NativeStdlibModule::Http, "response_final_url" | "responseFinalUrl") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_response_final_url",
                args: &[Int],
                ret: R::String,
            })
        }
        (NativeStdlibModule::Http, "response_duration_ms" | "responseDurationMs") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_response_duration_ms",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "response_close" | "responseClose") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_response_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "stream_status" | "streamStatus") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_stream_status",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "stream_read_chunk" | "streamReadChunk") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_stream_read_chunk",
                args: &[Int, Int, Int],
                ret: R::FutureString,
            })
        }
        (NativeStdlibModule::Http, "stream_close" | "streamClose") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_stream_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "server_new" | "serverNew") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_server_new",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "server_route_text" | "serverRouteText") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_server_route_text",
                args: &[Int, Handle, Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "server_route_json" | "serverRouteJson") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_server_route_json",
                args: &[Int, Handle, Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "server_route_echo" | "serverRouteEcho") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_server_route_echo",
                args: &[Int, Handle, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "server_route_delay" | "serverRouteDelay") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_server_route_delay",
                args: &[Int, Handle, Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "server_start" | "serverStart") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_server_start",
            args: &[Int, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "server_start_tls_files" | "serverStartTlsFiles") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_http_server_start_tls_files",
                args: &[Int, Handle, Handle, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "server_port" | "serverPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_server_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "server_shutdown" | "serverShutdown") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_server_shutdown",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "h2_connect_h2c" | "h2ConnectH2c") => Some(StdlibCallSpec {
            symbol: "adesh_std_h2_connect_h2c",
            args: &[Handle, Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "h2_connect_tls_file" | "h2ConnectTlsFile") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h2_connect_tls_file",
                args: &[Handle, Handle, Handle, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Http, "h2_request" | "h2Request") => Some(StdlibCallSpec {
            symbol: "adesh_std_h2_request",
            args: &[Int, Handle, Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "h2_request_cancel" | "h2RequestCancel") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h2_request_cancel",
                args: &[Int, Handle, Handle, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::Http, "h2_ping" | "h2Ping") => Some(StdlibCallSpec {
            symbol: "adesh_std_h2_ping",
            args: &[Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "h2_close" | "h2Close") => Some(StdlibCallSpec {
            symbol: "adesh_std_h2_close",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "h2_server_start_h2c" | "h2ServerStartH2c") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h2_server_start_h2c",
                args: &[Int, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "h2_server_start_tls_files" | "h2ServerStartTlsFiles") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h2_server_start_tls_files",
                args: &[Int, Handle, Handle, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "h2_server_port" | "h2ServerPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_h2_server_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "h2_server_shutdown" | "h2ServerShutdown") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h2_server_shutdown",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "h3_alpn" | "h3Alpn") => Some(StdlibCallSpec {
            symbol: "adesh_std_h3_alpn",
            args: &[],
            ret: R::String,
        }),
        (NativeStdlibModule::Http, "h3_qpack_static_only" | "h3QpackStaticOnly") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h3_qpack_static_only",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "h3_request" | "h3Request") => Some(StdlibCallSpec {
            symbol: "adesh_std_h3_request",
            args: &[Handle, Handle, Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::Http, "h3_server_start_tls_files" | "h3ServerStartTlsFiles") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h3_server_start_tls_files",
                args: &[Int, Handle, Handle, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "h3_server_start_tls_pem" | "h3ServerStartTlsPem") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h3_server_start_tls_pem",
                args: &[Int, Handle, Handle, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Http, "h3_server_port" | "h3ServerPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_h3_server_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Http, "h3_server_shutdown" | "h3ServerShutdown") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_h3_server_shutdown",
                args: &[Int],
                ret: R::Int,
            })
        }
        // `ATP.listen` / `ATP.connect` return AtpServer / AtpConnection objects
        // (same as the interpreter and NJIT). The integer C ABI handles cannot
        // answer `server.localPort()` through `aot_call_method`, so those two
        // constructors stay on the ATP module object path. Explicit
        // `listen_host_port` / `connect_host_port` keep the handle ABI.
        (NativeStdlibModule::Atp, "listen_host_port" | "listenHostPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_listen_host_port",
            args: &[Handle, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Atp, "connect_host_port" | "connectHostPort") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_atp_connect_host_port",
                args: &[Handle, Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Atp, "accept") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_accept",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Atp, "local_port" | "localPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_local_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Atp, "send") => Some(StdlibCallSpec {
            // Default 2-arg form; 3-arg `send_ex` is selected in resolve_stdlib_call_spec.
            symbol: "adesh_std_atp_send",
            args: &[Int, Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::Atp, "send_ex" | "sendEx") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_send_ex",
            args: &[Int, Handle, Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::Atp, "recv" | "receive") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_recv",
            args: &[Int],
            ret: R::String,
        }),
        (NativeStdlibModule::Atp, "poll") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_poll",
            args: &[Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::Atp, "close") => Some(StdlibCallSpec {
            symbol: "adesh_std_atp_close",
            args: &[Int],
            ret: R::Int,
        }),
        // Phase 21: std:websocket
        (NativeStdlibModule::WebSocket, "connect") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_connect",
            args: &[Handle, Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::WebSocket, "connect_tls_file" | "connectTlsFile") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_ws_connect_tls_file",
                args: &[Handle, Handle, Int, Int],
                ret: R::FutureInt,
            })
        }
        (NativeStdlibModule::WebSocket, "send_text" | "sendText") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_send_text",
            args: &[Int, Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::WebSocket, "send_ping" | "sendPing") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_send_ping",
            args: &[Int, Handle, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::WebSocket, "recv_text" | "recvText") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_recv_text",
            args: &[Int, Int],
            ret: R::FutureString,
        }),
        (NativeStdlibModule::WebSocket, "close") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_close",
            args: &[Int, Int, Handle],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::WebSocket, "server_bind" | "serverBind") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_server_bind",
            args: &[Handle],
            ret: R::Int,
        }),
        (NativeStdlibModule::WebSocket, "server_bind_tls_files" | "serverBindTlsFiles") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_ws_server_bind_tls_files",
                args: &[Handle, Handle, Handle],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::WebSocket, "server_port" | "serverPort") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_server_port",
            args: &[Int],
            ret: R::Int,
        }),
        (NativeStdlibModule::WebSocket, "server_accept" | "serverAccept") => Some(StdlibCallSpec {
            symbol: "adesh_std_ws_server_accept",
            args: &[Int, Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::WebSocket, "server_shutdown" | "serverShutdown") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_ws_server_shutdown",
                args: &[Int],
                ret: R::Int,
            })
        }
        // Phase 21: std:net:diagnostics
        // last_error/clear_error share the std:net thread-local so HTTP examples
        // can read NET-E### without importing raw sockets (WASM/WASI host-bridge).
        (NativeStdlibModule::NetDiagnostics, "last_error" | "lastError") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_last_error",
            args: &[],
            ret: R::String,
        }),
        (NativeStdlibModule::NetDiagnostics, "clear_error" | "clearError") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_clear_error",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "snapshot_json" | "snapshotJson") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_snapshot_json",
                args: &[],
                ret: R::String,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "active_connections" | "activeConnections") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_active_connections",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "open_tcp" | "openTcp") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_open_tcp",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "total_requests" | "totalRequests") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_total_requests",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "bytes_tx" | "bytesTx") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_bytes_tx",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "bytes_rx" | "bytesRx") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_bytes_rx",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "dns_hits" | "dnsHits") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_dns_hits",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "dns_misses" | "dnsMisses") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_dns_misses",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "pool_hits" | "poolHits") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_pool_hits",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "pool_misses" | "poolMisses") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_pool_misses",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "tls_handshakes" | "tlsHandshakes") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_tls_handshakes",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "active_ws" | "activeWs") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_active_ws",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "errors") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_errors",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "timeouts") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_timeouts",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "cancelled") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_diag_cancelled",
            args: &[],
            ret: R::Int,
        }),
        (NativeStdlibModule::NetDiagnostics, "set_tracing" | "setTracing") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_set_tracing",
                args: &[Int],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::NetDiagnostics, "trace_count" | "traceCount") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_net_diag_trace_count",
                args: &[],
                ret: R::Int,
            })
        }
        (NativeStdlibModule::Net, "interfaces_json" | "interfacesJson") => Some(StdlibCallSpec {
            symbol: "adesh_std_net_interfaces_json",
            args: &[],
            ret: R::String,
        }),
        (NativeStdlibModule::NetDns, "query_records_json" | "queryRecordsJson") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_dns_query_records_json",
                args: &[Handle, Handle, Int],
                ret: R::FutureString,
            })
        }
        (NativeStdlibModule::NetDns, "happy_eyeballs" | "happyEyeballs") => Some(StdlibCallSpec {
            symbol: "adesh_std_dns_happy_eyeballs",
            args: &[Handle, Int, Int],
            ret: R::FutureInt,
        }),
        (NativeStdlibModule::CryptoTls, "generate_self_signed_json" | "generateSelfSignedJson") => {
            Some(StdlibCallSpec {
                symbol: "adesh_std_tls_generate_self_signed_json",
                args: &[Handle],
                ret: R::String,
            })
        }
        (NativeStdlibModule::Http, "gzip_compress" | "gzipCompress") => Some(StdlibCallSpec {
            symbol: "adesh_std_http_gzip_compress",
            args: &[Handle],
            ret: R::String,
        }),
        _ => None,
    }
}

fn stdlib_ret_to_hir_type(ret: StdlibRetKind) -> HirType {
    match ret {
        StdlibRetKind::Int => HirType::Int,
        StdlibRetKind::Bool => HirType::Bool,
        StdlibRetKind::Float => HirType::Float,
        StdlibRetKind::String => HirType::String,
        StdlibRetKind::Any => HirType::Any,
        StdlibRetKind::ArrayString => HirType::Array(
            Box::new(HirType::String),
            crate::ir::hir::ArrayKind::Dynamic,
        ),
        StdlibRetKind::FutureInt => HirType::Promise(Box::new(HirType::Int)),
        StdlibRetKind::FutureString => HirType::Promise(Box::new(HirType::String)),
        StdlibRetKind::FutureAny => HirType::Promise(Box::new(HirType::Any)),
    }
}

/// Module-wide facts shared by every function lowered from one module.
#[derive(Default)]
pub struct ModuleScope {
    /// Top-level `let` / `thread_local let` bindings referenced from function
    /// bodies, mapped to their storage symbol, inferred type, and whether the
    /// symbol lives in `.tls` (Phase 18) rather than `.data`.
    pub globals: HashMap<String, (String, Option<HirType>, bool /* is_tls */)>,
    /// Class name -> parent class name.
    pub class_parents: HashMap<String, String>,
    /// Class name -> instance fields with optional default initializers.
    pub class_fields: HashMap<String, Vec<(String, Option<HirExpr>)>>,
    /// Method name -> classes (and extend targets) defining it as
    /// `Class_method`, most-derived class first.
    pub method_owners: HashMap<String, Vec<String>>,
    /// True when lowering for an ELF x86-64 AOT binary where DWARF `.eh_frame`
    /// and `__adesh_personality_v0` are linked. Disabled for in-memory NJIT.
    pub enable_native_unwind: bool,
    /// Imported virtual native stdlib aliases (`import "std:math" as math;` -> `Math`).
    pub stdlib_aliases: HashMap<String, NativeStdlibModule>,
    /// Aliases imported with explicit `std:` / `std::` prefix (Phase 21 async C-ABI surface).
    pub async_stdlib_aliases: HashSet<String>,
    /// Named imports from virtual native stdlib modules (`import { sqrt } from "std:math";`).
    pub stdlib_named_fns: HashMap<String, (NativeStdlibModule, String)>,
    /// Named OOP imports from unified net/URL modules (`import { SecurityPolicy } from TLS;`).
    pub oop_named_members: HashMap<String, (NativeStdlibModule, String)>,
    /// Struct name -> field name -> declared HirType.
    pub struct_fields: HashMap<String, HashMap<String, HirType>>,
    /// Phase 20: names of `async fn` definitions in this module.
    pub async_functions: HashSet<String>,
    /// Functions proven never to throw; see `throw_analysis`.
    pub non_throwing_functions: HashSet<String>,
}

pub fn default_variant_tags() -> HashMap<String, (i64, bool)> {
    let mut map = HashMap::new();
    map.insert("None".to_string(), (100, false));
    map.insert("Some".to_string(), (101, true));
    map.insert("Option::None".to_string(), (100, false));
    map.insert("Option::Some".to_string(), (101, true));
    map.insert("Ok".to_string(), (200, true));
    map.insert("Err".to_string(), (201, true));
    map.insert("Result::Ok".to_string(), (200, true));
    map.insert("Result::Err".to_string(), (201, true));
    map
}

pub type Diagnostics = Rc<RefCell<Vec<String>>>;

/// Native lowering refused the program: every listed construct would
/// otherwise have compiled to wrong code.
#[derive(Debug, Clone)]
pub struct NativeLoweringError {
    pub target: String,
    pub diagnostics: Vec<String>,
}

impl std::fmt::Display for NativeLoweringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "native backend cannot compile this program for target `{}` ({} unsupported construct(s)):",
            self.target,
            self.diagnostics.len()
        )?;
        for d in &self.diagnostics {
            write!(f, "\n  - {}", d)?;
        }
        Ok(())
    }
}

impl std::error::Error for NativeLoweringError {}

/// `Debug` variant name of a HIR node, without its payload.
fn hir_variant_name(node: &impl std::fmt::Debug) -> String {
    let s = format!("{:?}", node);
    let end = s.find(['(', ' ', '{']).unwrap_or(s.len());
    s[..end].to_string()
}

/// Switch plan for a match whose arms are all integer literals (or `|` of
/// them), optionally ending in one catch-all arm: `(value, arm index)` cases
/// in arm order (first arm wins on duplicates) plus the catch-all arm.
/// `None` when any arm needs general pattern testing, or when there are too
/// few cases for a switch to beat the plain compare chain.
/// True when a pattern (at any nesting depth) compares against a literal.
fn pattern_has_literal(p: &HirPattern) -> bool {
    match p {
        HirPattern::Literal(_) => true,
        HirPattern::Or(a, b) => pattern_has_literal(a) || pattern_has_literal(b),
        HirPattern::EnumVariant(_, subs) => subs.iter().any(pattern_has_literal),
        _ => false,
    }
}

fn int_switch_plan(arms: &[(HirPattern, HirExpr)]) -> Option<(Vec<(i64, usize)>, Option<usize>)> {
    fn collect(p: &HirPattern, arm: usize, out: &mut Vec<(i64, usize)>) -> bool {
        match p {
            // Values must fit a sign-extended imm32 compare operand.
            HirPattern::Literal(HirLiteral::Int(v)) if i32::try_from(*v).is_ok() => {
                if !out.iter().any(|(seen, _)| seen == v) {
                    out.push((*v, arm));
                }
                true
            }
            HirPattern::Or(a, b) => collect(a, arm, out) && collect(b, arm, out),
            _ => false,
        }
    }
    let mut cases = Vec::new();
    let mut default_arm = None;
    for (i, (pattern, _)) in arms.iter().enumerate() {
        match pattern {
            HirPattern::Wildcard | HirPattern::Variable(_) if i + 1 == arms.len() => {
                default_arm = Some(i);
            }
            _ if collect(pattern, i, &mut cases) => {}
            _ => return None,
        }
    }
    (cases.len() >= 4).then_some((cases, default_arm))
}

fn infer_hir_expr_type(expr: &HirExpr) -> Option<HirType> {
    match expr {
        HirExpr::Literal(lit) => match lit {
            // Untyped integer literals are language `int` (compact typeof/sizeof
            // via RuntimeValue::Int), not fixed `i64`.
            HirLiteral::Int(_) => Some(HirType::Int),
            HirLiteral::Float(_) | HirLiteral::F64(_) => Some(HirType::Float),
            HirLiteral::F32(_) => Some(HirType::F32),
            HirLiteral::Bool(_) => Some(HirType::Bool),
            HirLiteral::Char(_) => Some(HirType::Char),
            HirLiteral::String(_) => Some(HirType::String),
            HirLiteral::Null => Some(HirType::Null),
            HirLiteral::U8(_) => Some(HirType::U8),
            HirLiteral::U16(_) => Some(HirType::U16),
            HirLiteral::U32(_) => Some(HirType::U32),
            HirLiteral::U64(_) => Some(HirType::U64),
            HirLiteral::I8(_) => Some(HirType::I8),
            HirLiteral::I16(_) => Some(HirType::I16),
            HirLiteral::I32(_) => Some(HirType::I32),
            HirLiteral::I64(_) => Some(HirType::I64),
            HirLiteral::BigInt(_) => Some(HirType::U64),
            _ => None,
        },
        HirExpr::ArrayLiteral(elems) => {
            let elem_ty = if !elems.is_empty() {
                let first = infer_hir_expr_type(&elems[0]);
                if first.is_some() && elems.iter().all(|e| infer_hir_expr_type(e) == first) {
                    first.unwrap()
                } else {
                    HirType::Any
                }
            } else {
                HirType::Any
            };
            Some(HirType::Array(
                Box::new(elem_ty),
                crate::ir::hir::ArrayKind::Dynamic,
            ))
        }
        HirExpr::ObjectLiteral(_) => Some(HirType::Object),
        HirExpr::TupleLiteral(elems) => Some(HirType::Tuple(
            elems
                .iter()
                .map(|e| infer_hir_expr_type(e).unwrap_or(HirType::Any))
                .collect(),
        )),
        HirExpr::SetLiteral(_) => Some(HirType::Set(Box::new(HirType::Any))),
        HirExpr::BinaryOp(lhs, op, rhs) => {
            if matches!(
                op,
                BinOp::Eq
                    | BinOp::StrictEq
                    | BinOp::Ne
                    | BinOp::StrictNe
                    | BinOp::Lt
                    | BinOp::Le
                    | BinOp::Gt
                    | BinOp::Ge
                    | BinOp::In
                    | BinOp::Instanceof
            ) {
                return Some(HirType::Bool);
            }
            if matches!(op, BinOp::And | BinOp::Or) {
                let l = infer_hir_expr_type(lhs);
                let r = infer_hir_expr_type(rhs);
                if matches!(l, Some(HirType::Bool)) && matches!(r, Some(HirType::Bool)) {
                    return Some(HirType::Bool);
                }
                return None;
            }
            let l = infer_hir_expr_type(lhs);
            let r = infer_hir_expr_type(rhs);
            if matches!(op, BinOp::Add)
                && (matches!(l, Some(HirType::String)) || matches!(r, Some(HirType::String)))
            {
                return Some(HirType::String);
            }
            if matches!(op, BinOp::NullCoalesce) && matches!(l.as_ref(), Some(HirType::Null)) {
                return r;
            }
            if matches!(l, Some(HirType::Float | HirType::F64))
                || matches!(r, Some(HirType::Float | HirType::F64))
            {
                return Some(HirType::Float);
            }
            if matches!(l, Some(HirType::F32)) || matches!(r, Some(HirType::F32)) {
                return Some(HirType::F32);
            }
            l.or(r)
        }
        HirExpr::UnaryOp(op, inner) => {
            if matches!(op, UnaryOp::Not) {
                return Some(HirType::Bool);
            }
            if matches!(op, UnaryOp::Typeof) {
                return Some(HirType::String);
            }
            infer_hir_expr_type(inner)
        }
        HirExpr::Cast(_, ty) => Some(ty.clone()),
        HirExpr::Index(target, index) => match infer_hir_expr_type(target) {
            Some(HirType::Array(elem, _)) => Some(*elem),
            Some(HirType::Tuple(elems)) => tuple_elem_type_at(&elems, index),
            other => other,
        },
        HirExpr::Share(inner) => match infer_hir_expr_type(inner) {
            Some(HirType::Shared(inner_ty)) => Some(HirType::Shared(inner_ty)),
            other => Some(HirType::Shared(Box::new(other.unwrap_or(HirType::Any)))),
        },
        HirExpr::Downgrade(inner) => Some(HirType::Weak(Box::new(
            infer_hir_expr_type(inner).unwrap_or(HirType::Any),
        ))),
        HirExpr::Alloc(ty, _) => Some((**ty).clone()),
        HirExpr::NewInstance(name, _) => Some(HirType::Instance(clean_type_name(name).to_string())),
        HirExpr::Call(callee, _, _) => {
            if let HirExpr::LoadVar(fn_name) = &**callee {
                if matches!(
                    fn_name.as_str(),
                    "__validate_ptr" | "__live_handles" | "int" | "i64" | "sizeof" | "sizeOf"
                ) {
                    return Some(HirType::Int);
                }
                if matches!(fn_name.as_str(), "i32") {
                    return Some(HirType::I32);
                }
                if matches!(fn_name.as_str(), "i16") {
                    return Some(HirType::I16);
                }
                if matches!(fn_name.as_str(), "i8") {
                    return Some(HirType::I8);
                }
                if matches!(fn_name.as_str(), "u64" | "BigInt" | "bigint") {
                    return Some(HirType::U64);
                }
                if matches!(fn_name.as_str(), "u32") {
                    return Some(HirType::U32);
                }
                if matches!(fn_name.as_str(), "u16") {
                    return Some(HirType::U16);
                }
                if matches!(fn_name.as_str(), "u8") {
                    return Some(HirType::U8);
                }
                if matches!(fn_name.as_str(), "__alloc") {
                    // Raw memory: `alloc(n)` yields a pointer to n bytes of
                    // heap storage indexed in i64 slots (matching `Deref`'s
                    // 8-byte memory access). Use `*i64` (raw pointer type)
                    // rather than `ArrayKind::Raw` so runtime-managed
                    // `[T; raw]` arrays (`RuntimeValue::RawArray` handles)
                    // still route through `aot_get_index` / `aot_set_index`.
                    return Some(HirType::Class("*i64".to_string()));
                }
                if matches!(
                    fn_name.as_str(),
                    "float"
                        | "f64"
                        | "number"
                        | "Number"
                        | "clock"
                        | "sin"
                        | "cos"
                        | "tan"
                        | "sqrt"
                        | "exp"
                        | "log"
                        | "log10"
                        | "pow"
                        | "floor"
                        | "ceil"
                        | "round"
                        | "fabs"
                        | "fmod"
                        | "asin"
                        | "acos"
                        | "atan"
                        | "atan2"
                ) {
                    return Some(HirType::Float);
                }
                if matches!(fn_name.as_str(), "f32") {
                    return Some(HirType::F32);
                }
                if matches!(
                    fn_name.as_str(),
                    "bool" | "Boolean" | "hasKey" | "containsKey"
                ) {
                    return Some(HirType::Bool);
                }
                if matches!(
                    fn_name.as_str(),
                    "str"
                        | "string"
                        | "String"
                        | "typeof"
                        | "type"
                        | "typeOf"
                        | "concat"
                        | "str_concat"
                ) {
                    return Some(HirType::String);
                }
                // NOTE: "input" is intentionally excluded: aot_input returns a
                // runtime handle (u64), not a raw C-string pointer. Treating it as
                // HirType::String would cause aot_make_string to dereference the
                // handle value as a pointer and crash/hang.
            }
            None
        }
        HirExpr::Format(..) => Some(HirType::String),
        HirExpr::Match(_, arms) => {
            if !arms.is_empty()
                && arms
                    .iter()
                    .all(|(_, arm)| matches!(infer_hir_expr_type(arm), Some(HirType::Bool)))
            {
                return Some(HirType::Bool);
            }
            None
        }
        _ => None,
    }
}

/// Element type for `tuple[index]`. Const indexes pick the concrete slot;
/// dynamic indexes fall back to a common type, else `Any` (keep handle).
///
/// Keep `Any` as `Any` — coercing to `Int` re-boxes string/object handles via
/// `aot_make_int` and corrupts heterogeneous tuples like `(100, "ok")`.
fn tuple_elem_type_at(elems: &[HirType], index: &HirExpr) -> Option<HirType> {
    if elems.is_empty() {
        return Some(HirType::Any);
    }
    if let Some(idx) = eval_const_expr(index) {
        if idx >= 0 {
            if let Some(ty) = elems.get(idx as usize) {
                return Some(ty.clone());
            }
        }
        return Some(HirType::Any);
    }
    let first = &elems[0];
    if elems.iter().all(|t| t == first) {
        return Some(first.clone());
    }
    Some(HirType::Any)
}

pub(super) fn eval_const_expr(expr: &HirExpr) -> Option<i64> {
    match expr {
        HirExpr::Literal(HirLiteral::Int(n)) => Some(*n),
        HirExpr::Literal(HirLiteral::I64(n)) => Some(*n),
        HirExpr::Literal(HirLiteral::I32(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::I16(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::I8(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::U64(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::U32(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::U16(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::U8(n)) => Some(*n as i64),
        HirExpr::Literal(HirLiteral::BigInt(bi)) => {
            use num_traits::ToPrimitive;
            bi.to_i64()
        }
        HirExpr::BinaryOp(lhs, op, rhs) => {
            let l = eval_const_expr(lhs)?;
            let r = eval_const_expr(rhs)?;
            match op {
                // An overflowing result is left to the checked runtime operation.
                BinOp::Add => l.checked_add(r),
                BinOp::Sub => l.checked_sub(r),
                BinOp::Mul => l.checked_mul(r),
                BinOp::Div | BinOp::IntDiv => l.checked_div(r),
                BinOp::Mod => l.checked_rem(r),
                BinOp::And => Some(if l != 0 && r != 0 { 1 } else { 0 }),
                BinOp::Or => Some(if l != 0 || r != 0 { 1 } else { 0 }),
                BinOp::BitAnd => Some(l & r),
                BinOp::BitOr => Some(l | r),
                BinOp::BitXor => Some(l ^ r),
                BinOp::ShiftLeft => (r >= 0 && r < 64).then(|| l << r),
                BinOp::ShiftRight => (r >= 0 && r < 64).then(|| l >> r),
                BinOp::Eq | BinOp::StrictEq => Some(if l == r { 1 } else { 0 }),
                BinOp::Ne | BinOp::StrictNe => Some(if l != r { 1 } else { 0 }),
                BinOp::Lt => Some(if l < r { 1 } else { 0 }),
                BinOp::Le => Some(if l <= r { 1 } else { 0 }),
                BinOp::Gt => Some(if l > r { 1 } else { 0 }),
                BinOp::Ge => Some(if l >= r { 1 } else { 0 }),
                _ => None,
            }
        }
        HirExpr::UnaryOp(UnaryOp::Neg, inner) => eval_const_expr(inner)?.checked_neg(),
        HirExpr::UnaryOp(UnaryOp::BitNot, inner) => eval_const_expr(inner).map(|v| !v),
        _ => None,
    }
}

impl<'a> FunctionLoweringContext<'a> {
    pub fn new(
        func: &'a mut MachineFunction,
        module: &'a mut NativeModule,
        target: &'a TargetDescriptor,
    ) -> Self {
        let call_conv: Box<dyn CallingConvention> = match target.architecture {
            Architecture::AArch64 => Box::new(Aapcs64CallingConvention),
            Architecture::RiscV64 | Architecture::RiscV32 => Box::new(RiscVCallingConvention),
            Architecture::X86 => Box::new(SystemVI386CallingConvention),
            Architecture::I8086 => Box::new(Dos16CallingConvention),
            Architecture::Embedded(EmbeddedArchitecture::Avr) => Box::new(AvrCallingConvention),
            Architecture::Dsp56000 => Box::new(Dsp56000CallingConvention),
            _ => match target.operating_system {
                OperatingSystem::Windows => Box::new(WindowsX64CallingConvention),
                _ => Box::new(SystemVX64CallingConvention),
            },
        };

        Self {
            func,
            module,
            target,
            call_conv,
            local_vars: HashMap::new(),
            bigint_vars: std::collections::HashSet::new(),
            var_scopes: vec![HashMap::new()],
            var_scope_order: vec![Vec::new()],
            loop_stack: Vec::new(),
            try_stack: Vec::new(),
            defer_stack: Vec::new(),
            defer_ids: Vec::new(),
            next_defer_id: 1,
            emitting_defers: 0,
            in_catch_depth: 0,
            in_eh_landing_pad: false,
            eh_landing_pad_jobs: Vec::new(),
            cold_error_labels: HashMap::new(),
            cold_blocks: HashSet::new(),
            promoted_slots: Vec::new(),
            promoted_types: HashMap::new(),
            eh_pad_cache: HashMap::new(),
            eh_pad_counter: 0,
            current_stack_offset: match target.architecture {
                Architecture::X86 => 4,
                Architecture::I8086 => 2,
                Architecture::Embedded(EmbeddedArchitecture::Avr) | Architecture::Dsp56000 => 0,
                _ => 16,
            },
            current_block_id: 0,
            label_counter: 0,
            func_ret_type: None,
            sret_slot: None,
            fn_signatures: HashMap::new(),
            variant_tags: default_variant_tags(),
            diagnostics: Diagnostics::default(),
            enclosing_locals: HashSet::new(),
            captured_vars: HashMap::new(),
            captured_var_types: HashMap::new(),
            closure_env_slot: None,
            is_lambda_body: false,
            module_aliases: HashSet::new(),
            param_names: HashSet::new(),
            rest_functions: HashMap::new(),
            foreign_param_types: HashMap::new(),
            foreign_variadic: HashSet::new(),
            pod_layouts: HashMap::new(),
            scope: std::rc::Rc::default(),
            thread_handles: HashSet::new(),
            atomic_locals: HashSet::new(),
            i128_pairs: HashMap::new(),
            unboxed_raw_arrays: HashMap::new(),
            tracked_scope_stack: Vec::new(),
            next_tracked_scope_id: 1,
            scope_call_ranges: Vec::new(),
            escaping_vars: HashSet::new(),
            boxed_vars: HashSet::new(),
            current_let_non_escaping: false,
            match_scrutinee_handle: None,
            match_scrutinee_enum: None,
            coro_frame_slot: None,
            coro_waker_slot: None,
            coro_live_slots: HashMap::new(),
            coro_live_ordered: Vec::new(),
            coro_next_state: 1,
            coro_resume_targets: Vec::new(),
        }
    }

    pub fn with_signatures(
        func: &'a mut MachineFunction,
        module: &'a mut NativeModule,
        target: &'a TargetDescriptor,
        func_ret_type: Option<HirType>,
        fn_signatures: HashMap<String, (Vec<HirType>, Option<HirType>)>,
        variant_tags: HashMap<String, (i64, bool)>,
    ) -> Self {
        let call_conv: Box<dyn CallingConvention> = match target.architecture {
            Architecture::AArch64 => Box::new(Aapcs64CallingConvention),
            Architecture::RiscV64 | Architecture::RiscV32 => Box::new(RiscVCallingConvention),
            Architecture::X86 => Box::new(SystemVI386CallingConvention),
            Architecture::I8086 => Box::new(Dos16CallingConvention),
            Architecture::Embedded(EmbeddedArchitecture::Avr) => Box::new(AvrCallingConvention),
            Architecture::Dsp56000 => Box::new(Dsp56000CallingConvention),
            _ => match target.operating_system {
                OperatingSystem::Windows => Box::new(WindowsX64CallingConvention),
                _ => Box::new(SystemVX64CallingConvention),
            },
        };

        Self {
            func,
            module,
            target,
            call_conv,
            local_vars: HashMap::new(),
            bigint_vars: std::collections::HashSet::new(),
            var_scopes: vec![HashMap::new()],
            var_scope_order: vec![Vec::new()],
            loop_stack: Vec::new(),
            try_stack: Vec::new(),
            defer_stack: Vec::new(),
            defer_ids: Vec::new(),
            next_defer_id: 1,
            emitting_defers: 0,
            in_catch_depth: 0,
            in_eh_landing_pad: false,
            eh_landing_pad_jobs: Vec::new(),
            cold_error_labels: HashMap::new(),
            cold_blocks: HashSet::new(),
            promoted_slots: Vec::new(),
            promoted_types: HashMap::new(),
            eh_pad_cache: HashMap::new(),
            eh_pad_counter: 0,
            current_stack_offset: match target.architecture {
                Architecture::X86 => 4,
                Architecture::I8086 => 2,
                Architecture::Embedded(EmbeddedArchitecture::Avr) | Architecture::Dsp56000 => 0,
                _ => 16,
            },
            current_block_id: 0,
            label_counter: 0,
            func_ret_type,
            sret_slot: None,
            fn_signatures,
            variant_tags,
            diagnostics: Diagnostics::default(),
            enclosing_locals: HashSet::new(),
            captured_vars: HashMap::new(),
            captured_var_types: HashMap::new(),
            closure_env_slot: None,
            is_lambda_body: false,
            module_aliases: HashSet::new(),
            param_names: HashSet::new(),
            rest_functions: HashMap::new(),
            foreign_param_types: HashMap::new(),
            foreign_variadic: HashSet::new(),
            pod_layouts: HashMap::new(),
            scope: std::rc::Rc::default(),
            thread_handles: HashSet::new(),
            atomic_locals: HashSet::new(),
            i128_pairs: HashMap::new(),
            unboxed_raw_arrays: HashMap::new(),
            tracked_scope_stack: Vec::new(),
            next_tracked_scope_id: 1,
            scope_call_ranges: Vec::new(),
            escaping_vars: HashSet::new(),
            boxed_vars: HashSet::new(),
            current_let_non_escaping: false,
            match_scrutinee_handle: None,
            match_scrutinee_enum: None,
            coro_frame_slot: None,
            coro_waker_slot: None,
            coro_live_slots: HashMap::new(),
            coro_live_ordered: Vec::new(),
            coro_next_state: 1,
            coro_resume_targets: Vec::new(),
        }
    }

    /// Spill all coroutine live locals from their native stack slots into the heap coroutine frame.
    fn emit_coro_spill_live_locals(&mut self, frame_ptr: VirtualRegister) {
        let slots = self.coro_live_ordered.clone();
        for (_, stack_off, frame_off) in slots {
            let tmp = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(tmp)),
                src: MachineOperand::StackSlot(stack_off),
            });
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Virtual(frame_ptr),
                    offset: frame_off,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(tmp)),
                size: 8,
            });
        }
    }

    /// Reload all coroutine live locals from the heap coroutine frame into their native stack slots.
    fn emit_coro_reload_live_locals(&mut self, frame_ptr: VirtualRegister) {
        let slots = self.coro_live_ordered.clone();
        for (_, stack_off, frame_off) in slots {
            let tmp = self.func.alloc_vreg();
            self.emit(MachineInstruction::Load {
                dst: MachineOperand::Register(MachineRegister::Virtual(tmp)),
                src: MachineOperand::Memory {
                    base: MachineRegister::Virtual(frame_ptr),
                    offset: frame_off,
                    index: None,
                },
                size: 8,
            });
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(stack_off),
                src: MachineOperand::Register(MachineRegister::Virtual(tmp)),
            });
        }
    }

    /// Finish a coroutine poll: release owned locals, transfer a returned local
    /// out of the frame, and spill the cleared slots so `__coro_drop` cannot
    /// destroy a value the future result still owns.
    fn emit_coro_complete_cleanup(&mut self, transferred: Option<&str>) {
        self.emit_exit_scopes_down_to_non_destructive(0, transferred);
        if let Some(name) = transferred {
            self.emit_coro_forget_owned_local(name);
        }
        if let Some(frame_slot) = self.coro_frame_slot {
            let frame_ptr = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(frame_ptr)),
                src: MachineOperand::StackSlot(frame_slot),
            });
            self.emit_coro_spill_live_locals(frame_ptr);
        }
    }

    /// Leave a coroutine poll after an uncaught throw: destroy owned locals,
    /// mark the frame panicked, and return a status the awaiter can observe.
    fn emit_coro_panic_exit(&mut self) {
        self.emit_coro_complete_cleanup(None);
        let Some(frame_slot) = self.coro_frame_slot else {
            self.emit(MachineInstruction::Return);
            return;
        };
        let frame_ptr = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(frame_ptr)),
            src: MachineOperand::StackSlot(frame_slot),
        });
        let panicked = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(panicked)),
            src: MachineOperand::Immediate(crate::backends::native::coroutine::CORO_STATE_PANICKED),
        });
        self.emit(MachineInstruction::Store {
            dst: MachineOperand::Memory {
                base: MachineRegister::Virtual(frame_ptr),
                offset: crate::backends::native::coroutine::CORO_OFF_STATE,
                index: None,
            },
            src: MachineOperand::Register(MachineRegister::Virtual(panicked)),
            size: 8,
        });
        let ret_phys = self.return_reg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            src: MachineOperand::Immediate(crate::backends::native::coroutine::CORO_POLL_PANICKED),
        });
        self.emit(MachineInstruction::Return);
    }

    /// Drop ownership of a returned coroutine local without destroying it.
    fn emit_coro_forget_owned_local(&mut self, name: &str) {
        let Some((slot, ty)) = self.local_vars.get(name).cloned() else {
            return;
        };
        if !self.is_owned_handle_type(ty.as_ref()) {
            return;
        }
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(slot),
            src: MachineOperand::Immediate(0),
        });
        let Some(frame_slot) = self.coro_frame_slot else {
            return;
        };
        let Some(&(_, frame_off)) = self.coro_live_slots.get(name) else {
            return;
        };
        let frame_ptr = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(frame_ptr)),
            src: MachineOperand::StackSlot(frame_slot),
        });
        let zero = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(zero)),
            src: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::Store {
            dst: MachineOperand::Memory {
                base: MachineRegister::Virtual(frame_ptr),
                offset: frame_off,
                index: None,
            },
            src: MachineOperand::Register(MachineRegister::Virtual(zero)),
            size: 8,
        });
    }

    /// Returns true if `spawn <inner>` spawns a native async future (not a legacy sync OS thread).
    fn is_async_spawn_expr(&self, inner: &HirExpr) -> bool {
        if let HirExpr::Call(callee, _, _) = inner
            && let HirExpr::LoadVar(name) = &**callee
        {
            if self.scope.async_functions.contains(name) {
                return true;
            }
            if let Some((stdlib_mod, method)) = self.scope.stdlib_named_fns.get(name)
                && let Some(spec) = stdlib_call_spec(*stdlib_mod, method, None)
            {
                return matches!(
                    spec.ret,
                    StdlibRetKind::FutureInt
                        | StdlibRetKind::FutureString
                        | StdlibRetKind::FutureAny
                );
            }
        }
        matches!(self.infer_expr_type(inner), Some(HirType::Promise(_)))
    }

    /// Names visible to a lambda or nested function defined at this point.
    fn locals_for_nested(&self) -> HashSet<String> {
        let mut names = self.enclosing_locals.clone();
        names.extend(self.local_vars.keys().cloned());
        names.extend(self.captured_vars.keys().cloned());
        names
    }
}

/// Analyze a lambda body and collect all variable names that are free in the lambda
/// but present in the enclosing scope.
fn collect_lambda_captures(
    body: &[HirStmt],
    params: &[(String, Option<HirType>)],
    enclosing_scope: &HashSet<String>,
) -> Vec<String> {
    let param_set: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
    let mut local_set: HashSet<String> = HashSet::new();
    let mut captured = Vec::new();
    let mut captured_set = HashSet::new();

    fn collect_pattern_bindings(pat: &HirPattern, out: &mut HashSet<String>) {
        match pat {
            HirPattern::Variable(name) => {
                out.insert(name.clone());
            }
            HirPattern::Or(a, b) => {
                collect_pattern_bindings(a, out);
                collect_pattern_bindings(b, out);
            }
            HirPattern::EnumVariant(_, subs) => {
                for s in subs {
                    collect_pattern_bindings(s, out);
                }
            }
            HirPattern::Wildcard | HirPattern::Literal(_) => {}
        }
    }

    fn scan_expr(
        expr: &HirExpr,
        param_set: &HashSet<String>,
        local_set: &HashSet<String>,
        enclosing_scope: &HashSet<String>,
        captured: &mut Vec<String>,
        captured_set: &mut HashSet<String>,
    ) {
        match expr {
            HirExpr::LoadVar(name) => {
                if !param_set.contains(name)
                    && !local_set.contains(name)
                    && enclosing_scope.contains(name)
                    && !captured_set.contains(name)
                {
                    captured_set.insert(name.clone());
                    captured.push(name.clone());
                }
            }
            HirExpr::StoreVar(name, val) => {
                if !param_set.contains(name)
                    && !local_set.contains(name)
                    && enclosing_scope.contains(name)
                    && !captured_set.contains(name)
                {
                    captured_set.insert(name.clone());
                    captured.push(name.clone());
                }
                scan_expr(
                    val,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::BinaryOp(l, _, r) => {
                scan_expr(
                    l,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    r,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::UnaryOp(_, inner) | HirExpr::Cast(inner, _) => {
                scan_expr(
                    inner,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::Call(callee, args, _) => {
                scan_expr(
                    callee,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                for a in args {
                    scan_expr(
                        a,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::MethodCall(target, _, args) => {
                scan_expr(
                    target,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                for a in args {
                    scan_expr(
                        a,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::Conditional(c, t, e) => {
                scan_expr(
                    c,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    t,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    e,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::ArrayLiteral(elems)
            | HirExpr::SetLiteral(elems)
            | HirExpr::TupleLiteral(elems) => {
                for el in elems {
                    scan_expr(
                        el,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::DictLiteral(entries) => {
                for (k, v) in entries {
                    scan_expr(
                        k,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                    scan_expr(
                        v,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
                for (_, v) in entries {
                    scan_expr(
                        v,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::MemberAccess(target, _) => {
                scan_expr(
                    target,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::SetMember(target, _, val) => {
                scan_expr(
                    target,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    val,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::Index(target, idx) => {
                scan_expr(
                    target,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    idx,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::Update(inner, _, _) => {
                scan_expr(
                    inner,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::Match(scrut, arms) => {
                scan_expr(
                    scrut,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                for (pat, arm) in arms {
                    let mut arm_locals = local_set.clone();
                    collect_pattern_bindings(pat, &mut arm_locals);
                    scan_expr(
                        arm,
                        param_set,
                        &arm_locals,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::Range(l, r, _) => {
                scan_expr(
                    l,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    r,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::Format(inner, _)
            | HirExpr::NonNull(inner)
            | HirExpr::OptionalGet(inner, _)
            | HirExpr::Spread(inner)
            | HirExpr::Await(inner)
            | HirExpr::Spawn(inner)
            | HirExpr::Move(inner) => {
                scan_expr(
                    inner,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirExpr::NewInstance(_, args) => {
                for a in args {
                    scan_expr(
                        a,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirExpr::Lambda(inner_params, inner_body, _) => {
                let mut inner_locals = local_set.clone();
                for (p, _) in inner_params {
                    inner_locals.insert(p.clone());
                }
                for s in inner_body.as_ref() {
                    scan_stmt(
                        s,
                        param_set,
                        &mut inner_locals,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            _ => {}
        }
    }

    fn scan_stmt(
        stmt: &HirStmt,
        param_set: &HashSet<String>,
        local_set: &mut HashSet<String>,
        enclosing_scope: &HashSet<String>,
        captured: &mut Vec<String>,
        captured_set: &mut HashSet<String>,
    ) {
        match stmt {
            HirStmt::Let { name, init, .. } => {
                if let Some(i) = init {
                    scan_expr(
                        i,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
                local_set.insert(name.clone());
            }
            HirStmt::LetTuple { names, init, .. } => {
                if let Some(i) = init {
                    scan_expr(
                        i,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
                for n in names {
                    local_set.insert(n.clone());
                }
            }
            HirStmt::Assign { target, value, .. } => {
                scan_expr(
                    target,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_expr(
                    value,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirStmt::Expr(e) => {
                scan_expr(
                    e,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirStmt::Return(ret_opt) => {
                if let Some(e) = ret_opt {
                    scan_expr(
                        e,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                scan_expr(
                    cond,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_stmt(
                    then_branch,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                if let Some(eb) = else_branch {
                    scan_stmt(
                        eb,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            HirStmt::While { cond, body } => {
                scan_expr(
                    cond,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                scan_stmt(
                    body,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirStmt::ForIn { var, iter, body } => {
                scan_expr(
                    iter,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
                local_set.insert(var.clone());
                scan_stmt(
                    body,
                    param_set,
                    local_set,
                    enclosing_scope,
                    captured,
                    captured_set,
                );
            }
            HirStmt::Block(stmts) => {
                for s in stmts {
                    scan_stmt(
                        s,
                        param_set,
                        local_set,
                        enclosing_scope,
                        captured,
                        captured_set,
                    );
                }
            }
            _ => {}
        }
    }

    for s in body {
        scan_stmt(
            s,
            &param_set,
            &mut local_set,
            enclosing_scope,
            &mut captured,
            &mut captured_set,
        );
    }
    captured
}

impl<'a> FunctionLoweringContext<'a> {
    /// Report `name` if it resolves only to an enclosing function's local.
    fn check_capture(&mut self, name: &str) -> bool {
        if self.captured_vars.contains_key(name) {
            return false;
        }
        if !self.local_vars.contains_key(name) && self.enclosing_locals.contains(name) {
            self.unsupported(format!(
                "unresolved capture of enclosing variable `{}`",
                name
            ));
            return true;
        }
        false
    }

    /// Record a construct this backend cannot lower correctly. Lowering
    /// continues (so every problem is reported at once) but
    /// `lower_hir_module` returns `Err`.
    pub fn unsupported(&mut self, what: impl Into<String>) {
        self.diagnostics
            .borrow_mut()
            .push(format!("in `{}`: {}", self.func.name, what.into()));
    }

    /// Lower `for (var in start..end)` / `start..=end` without materializing a
    /// heap array via `aot_make_range`.
    ///
    /// - Fast path A: closed-form O(1) folding for single-statement integer
    ///   accumulators (`acc = acc +/- K`, `acc = acc +/- i`, `acc = acc +/- i * K`).
    /// - Fast path B: direct stack-local `i64` loop counter with zero heap
    ///   allocation and zero FFI calls per iteration.
    fn try_lower_for_range(
        &mut self,
        var: &str,
        start: &HirExpr,
        end: &HirExpr,
        inclusive: bool,
        body: &HirStmt,
    ) -> bool {
        // Ranges count in whole numbers: a float bound loses its fraction.
        let whole = |ctx: &Self, bound: &HirExpr| {
            if is_float_type(ctx.infer_expr_type(bound).as_ref()) {
                HirExpr::Cast(Box::new(bound.clone()), HirType::I64)
            } else {
                bound.clone()
            }
        };
        let (start, end) = (whole(self, start), whole(self, end));
        self.lower_for_range_loop(var, &start, &end, inclusive, body, true)
    }

    fn lower_for_range_loop(
        &mut self,
        var: &str,
        start: &HirExpr,
        end: &HirExpr,
        inclusive: bool,
        body: &HirStmt,
        may_fold: bool,
    ) -> bool {
        fn is_int_ty(ty: Option<&HirType>) -> bool {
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

        fn extract_int_lit(expr: &HirExpr) -> Option<i64> {
            match expr {
                HirExpr::Literal(HirLiteral::Int(n)) => Some(*n),
                HirExpr::Literal(HirLiteral::I64(n)) => Some(*n),
                HirExpr::Literal(HirLiteral::I32(n)) => Some(*n as i64),
                HirExpr::Literal(HirLiteral::I16(n)) => Some(*n as i64),
                HirExpr::Literal(HirLiteral::I8(n)) => Some(*n as i64),
                HirExpr::Literal(HirLiteral::U64(n)) => i64::try_from(*n).ok(),
                HirExpr::Literal(HirLiteral::U32(n)) => Some(*n as i64),
                HirExpr::Literal(HirLiteral::U16(n)) => Some(*n as i64),
                HirExpr::Literal(HirLiteral::U8(n)) => Some(*n as i64),
                _ => None,
            }
        }

        let start_ty = self.infer_expr_type(start);
        let end_ty = self.infer_expr_type(end);
        if !is_int_ty(start_ty.as_ref()) || !is_int_ty(end_ty.as_ref()) {
            return false;
        }

        // Fast path A: a loop with constant bounds that only adds up a constant
        // or its own variable has a constant total. If adding it overflows, the
        // loop runs instead, so the error leaves the same partial sum behind.
        let single_stmt: Option<&HirStmt> = match body {
            HirStmt::Block(stmts) if stmts.len() == 1 => Some(&stmts[0]),
            HirStmt::Block(_) => None,
            other => Some(other),
        };
        if let Some(stmt) = single_stmt {
            let assign_opt: Option<(&String, &HirExpr)> = match stmt {
                HirStmt::Assign {
                    target: HirExpr::LoadVar(target_name),
                    value,
                    ..
                } => Some((target_name, value)),
                HirStmt::Expr(HirExpr::StoreVar(target_name, value)) => {
                    Some((target_name, value.as_ref()))
                }
                _ => None,
            };
            if let Some((target_name, rhs)) = assign_opt
                && may_fold
                // The overflow flag is needed below.
                && self.target.architecture == Architecture::X86_64
                && target_name != var
                && !self.local_vars.contains_key(var)
                && !self.captured_vars.contains_key(target_name)
                && let Some(&(target_slot, ref target_ty)) = self.local_vars.get(target_name)
                && matches!(target_ty, Some(HirType::Int | HirType::I64))
                && let HirExpr::BinaryOp(lhs_bin, op, rhs_bin) = rhs
                && matches!(op, BinOp::Add | BinOp::Sub)
                && matches!(lhs_bin.as_ref(), HirExpr::LoadVar(name) if name == target_name)
                && let (Some(first), Some(limit)) = (extract_int_lit(start), extract_int_lit(end))
            {
                // Each term as `constant + scale * variable`.
                let term = match rhs_bin.as_ref() {
                    HirExpr::LoadVar(name) if name == var => Some((0, 1)),
                    HirExpr::BinaryOp(a, BinOp::Mul, b) => match (a.as_ref(), b.as_ref()) {
                        (HirExpr::LoadVar(name), k) | (k, HirExpr::LoadVar(name))
                            if name == var =>
                        {
                            extract_int_lit(k).map(|k| (0, k))
                        }
                        _ => None,
                    },
                    other => extract_int_lit(other).map(|k| (k, 0)),
                };
                if let Some((constant, scale)) = term
                    && let Some(total) =
                        constant_loop_total(first, limit, inclusive, constant, scale)
                {
                    let slow_lbl = self.fresh_label("range_fold_slow");
                    let store_lbl = self.fresh_label("range_fold_store");
                    let done_lbl = self.fresh_label("range_fold_done");
                    let total_reg = self.emit_imm_vreg(total);
                    let acc =
                        MachineOperand::Register(MachineRegister::Virtual(self.func.alloc_vreg()));
                    self.emit(MachineInstruction::Move {
                        dst: acc.clone(),
                        src: MachineOperand::StackSlot(target_slot),
                    });
                    let src = MachineOperand::Register(MachineRegister::Virtual(total_reg));
                    self.emit(if *op == BinOp::Add {
                        MachineInstruction::Add {
                            dst: acc.clone(),
                            src,
                        }
                    } else {
                        MachineInstruction::Sub {
                            dst: acc.clone(),
                            src,
                        }
                    });
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Overflow,
                        target: slow_lbl.clone(),
                    });
                    self.emit(MachineInstruction::Branch {
                        target: store_lbl.clone(),
                    });
                    self.current_block_id = self.func.create_block(&store_lbl);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(target_slot),
                        src: acc,
                    });
                    self.emit(MachineInstruction::Branch {
                        target: done_lbl.clone(),
                    });
                    self.current_block_id = self.func.create_block(&slow_lbl);
                    let lowered =
                        self.lower_for_range_loop(var, start, end, inclusive, body, false);
                    debug_assert!(lowered);
                    self.emit(MachineInstruction::Branch {
                        target: done_lbl.clone(),
                    });
                    self.current_block_id = self.func.create_block(&done_lbl);
                    return true;
                }
            }
        }

        // Fast path A2: register-promoted pure-integer loop (zero stack traffic per iter)
        if crate::backends::native::reg_loop_opt::try_emit_reg_promoted_for_range(
            self, var, start, end, inclusive, body,
        ) {
            return true;
        }

        // Fast path B: direct integer range loop (zero heap allocation, zero FFI per iter)
        let s_reg = self.lower_expression(start);
        let e_reg = self.lower_expression(end);

        let end_slot = self.alloc_stack_slot(8);
        let end_off = -(end_slot + 8);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(end_off),
            src: MachineOperand::Register(MachineRegister::Virtual(e_reg)),
        });

        let existing = self.local_vars.contains_key(var);
        let var_slot = if let Some(&(s, _)) = self.local_vars.get(var) {
            s
        } else {
            let s = self.alloc_stack_slot(8);
            let off = -(s + 8);
            self.declare_local(var, off, Some(HirType::Int));
            off
        };
        // The body sees a copy of the counter if it might assign the variable,
        // or if the variable outlives the loop.
        let counter_slot =
            if existing || crate::backends::native::reg_loop_opt::may_assign_var(body, var) {
                -(self.alloc_stack_slot(8) + 8)
            } else {
                var_slot
            };
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(counter_slot),
            src: MachineOperand::Register(MachineRegister::Virtual(s_reg)),
        });

        let start_lbl = self.fresh_label("for_range_start");
        let step_lbl = self.fresh_label("for_range_step");
        let end_lbl = self.fresh_label("for_range_end");

        self.loop_stack.push(LoopContext {
            start_label: start_lbl.clone(),
            step_label: step_lbl.clone(),
            end_label: end_lbl.clone(),
            idx_slot: Some(counter_slot),
            defer_mark: self.defer_stack.len(),
            tracked_scope_mark: self.tracked_scope_stack.len(),
        });

        self.emit(MachineInstruction::Branch {
            target: start_lbl.clone(),
        });

        let start_id = self.func.create_block(&start_lbl);
        self.current_block_id = start_id;

        let cur_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
            src: MachineOperand::StackSlot(counter_slot),
        });
        let lim_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(lim_reg)),
            src: MachineOperand::StackSlot(end_off),
        });
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(lim_reg)),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: if inclusive {
                ConditionCode::GreaterThan
            } else {
                ConditionCode::GreaterOrEqual
            },
            target: end_lbl.clone(),
        });

        if counter_slot != var_slot {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(var_slot),
                src: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
            });
        }
        let body_defer_mark = self.defer_stack.len();
        self.lower_statement(body);
        if !self.block_is_terminated() {
            self.run_defers_down_to(body_defer_mark);
            self.emit(MachineInstruction::Branch {
                target: step_lbl.clone(),
            });
        } else {
            self.discard_defers_down_to(body_defer_mark);
        }

        let step_id = self.func.create_block(&step_lbl);
        self.current_block_id = step_id;
        let inc_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(inc_reg)),
            src: MachineOperand::StackSlot(counter_slot),
        });
        if inclusive {
            // Nothing follows the largest integer.
            let limit = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(limit)),
                src: MachineOperand::StackSlot(end_off),
            });
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(inc_reg)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(limit)),
            });
            self.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: end_lbl.clone(),
            });
            let next_lbl = self.fresh_label("for_range_next");
            self.emit(MachineInstruction::Branch {
                target: next_lbl.clone(),
            });
            self.current_block_id = self.func.create_block(&next_lbl);
        }
        self.emit(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(inc_reg)),
            src: MachineOperand::Immediate(1),
        });
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(counter_slot),
            src: MachineOperand::Register(MachineRegister::Virtual(inc_reg)),
        });
        self.emit(MachineInstruction::Branch { target: start_lbl });

        let end_id = self.func.create_block(&end_lbl);
        self.current_block_id = end_id;

        self.loop_stack.pop();
        if !existing {
            self.local_vars.remove(var);
            if let Some(scope) = self.var_scopes.last_mut() {
                scope.remove(var);
            }
            if let Some(order) = self.var_scope_order.last_mut() {
                order.retain(|name| name != var);
            }
        }
        true
    }

    pub fn is_expr_float(&self, expr: &HirExpr, vreg: VirtualRegister) -> bool {
        if self.func.vreg_class(vreg) == RegisterClass::Float {
            return true;
        }
        if let HirExpr::LoadVar(name) = expr {
            if let Some(ty) = self.var_type(name) {
                return is_float_type(Some(&ty));
            }
        }
        is_float_type(infer_hir_expr_type(expr).as_ref())
    }

    pub fn is_expr_f32(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::LoadVar(name) => {
                if let Some(ty) = self.var_type(name) {
                    return is_f32_type(Some(&ty));
                }
            }
            HirExpr::BinaryOp(..) | HirExpr::Call(..) | HirExpr::MethodCall(..) => {
                return is_f32_type(self.infer_expr_type(expr).as_ref());
            }
            HirExpr::UnaryOp(_, inner) => {
                return self.is_expr_f32(inner);
            }
            HirExpr::Cast(_, ty) => {
                return is_f32_type(Some(ty));
            }
            HirExpr::Literal(HirLiteral::F32(_)) => {
                return true;
            }
            _ => {}
        }
        is_f32_type(infer_hir_expr_type(expr).as_ref())
    }

    /// True when `expr` is guaranteed to evaluate to an unboxed machine integer
    /// (never a tagged heap handle such as an unchecked array element load).
    pub fn is_guaranteed_raw_int(&self, expr: &HirExpr) -> bool {
        fn is_int_ty(ty: Option<&HirType>) -> bool {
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
        match expr {
            HirExpr::Literal(lit) => matches!(
                lit,
                HirLiteral::Int(_)
                    | HirLiteral::I8(_)
                    | HirLiteral::I16(_)
                    | HirLiteral::I32(_)
                    | HirLiteral::I64(_)
                    | HirLiteral::U8(_)
                    | HirLiteral::U16(_)
                    | HirLiteral::U32(_)
                    | HirLiteral::U64(_)
            ),
            HirExpr::LoadVar(name) => {
                !self.captured_vars.contains_key(name) && is_int_ty(self.var_type(name).as_ref())
            }
            // Integer remainder lowers to Mod/UMod, even if the dividend
            // arrived in an untyped word. Big integers use a handle instead.
            HirExpr::BinaryOp(_, BinOp::Mod, rhs)
                if self.is_guaranteed_raw_int(rhs)
                    && !self.is_bigint_expr(expr)
                    && is_int_ty(self.infer_expr_type(expr).as_ref()) =>
            {
                true
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                matches!(
                    op,
                    BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::BitAnd
                        | BinOp::BitOr
                        | BinOp::BitXor
                        | BinOp::ShiftLeft
                        | BinOp::ShiftRight
                ) && self.is_guaranteed_raw_int(lhs)
                    && self.is_guaranteed_raw_int(rhs)
            }
            HirExpr::UnaryOp(UnaryOp::Neg | UnaryOp::BitNot, inner) => {
                self.is_guaranteed_raw_int(inner)
            }
            _ => false,
        }
    }

    /// Run (and drain) ALL pending defers, innermost first. Used at an
    /// unconditional function fall-through, where no alternate path needs the
    /// compile-time stack preserved.
    pub fn run_defers(&mut self) {
        while let Some(stmt) = self.defer_stack.pop() {
            let _ = self.defer_ids.pop();
            self.lower_statement(&stmt);
        }
    }

    /// Run (and drain) defers registered above `mark` (a previously captured
    /// `defer_stack.len()`), innermost first. Used at block/loop exits.
    pub fn run_defers_down_to(&mut self, mark: usize) {
        self.emitting_defers += 1;
        while self.defer_stack.len() > mark {
            let stmt = self.defer_stack.pop().expect("defer mark invariant");
            let _ = self.defer_ids.pop();
            self.lower_statement(&stmt);
        }
        self.emitting_defers = self.emitting_defers.saturating_sub(1);
    }

    /// Emit pending defers above `mark` without draining the compile-time
    /// stack. Used on a conditional throw/return path so sibling CFG arms can
    /// still see outer defers for their own epilogues.
    fn emit_defers_since(&mut self, mark: usize) {
        let pending: Vec<HirStmt> = self
            .defer_stack
            .get(mark..)
            .unwrap_or(&[])
            .iter()
            .rev()
            .cloned()
            .collect();
        self.emitting_defers += 1;
        for stmt in pending {
            self.lower_statement(&stmt);
        }
        self.emitting_defers = self.emitting_defers.saturating_sub(1);
    }

    /// Drop compile-time defer entries above `mark` without emitting them.
    /// Used after a terminating then/else/block arm that already ran cleanup
    /// via `emit_defers_since` / `Return` / `Throw`, so branch-local defers
    /// (e.g. `if (c) { defer { … }; return }`) do not leak onto sibling arms.
    fn discard_defers_down_to(&mut self, mark: usize) {
        while self.defer_stack.len() > mark {
            let _ = self.defer_stack.pop();
            let _ = self.defer_ids.pop();
        }
    }

    /// Declare a local variable in the innermost scope (and the flat lookup
    /// map). Shadowing an outer binding is allowed; the outer binding is
    /// restored when the enclosing block exits.
    pub fn declare_local(&mut self, name: &str, slot: i32, ty: Option<HirType>) {
        self.local_vars.insert(name.to_string(), (slot, ty.clone()));
        if let Some(top) = self.var_scopes.last_mut() {
            top.insert(name.to_string(), (slot, ty));
        }
        if let Some(order) = self.var_scope_order.last_mut() {
            order.retain(|existing| existing != name);
            order.push(name.to_string());
        }
    }

    /// Static type of a variable: a local binding wins over a module global.
    fn var_type(&self, name: &str) -> Option<HirType> {
        if let Some((_, ty)) = self.local_vars.get(name) {
            return ty.clone();
        }
        if self.captured_vars.contains_key(name) {
            return self.captured_var_types.get(name).cloned();
        }
        self.global_for(name).and_then(|(_, ty, _)| ty)
    }

    /// The module global `name` resolves to, unless a local or captured
    /// binding shadows it. The bool is `true` for thread-local symbols.
    fn global_for(&self, name: &str) -> Option<(String, Option<HirType>, bool)> {
        if self.local_vars.contains_key(name) || self.captured_vars.contains_key(name) {
            return None;
        }
        self.scope.globals.get(name).cloned()
    }

    fn emit_global_addr(&mut self, sym: &str, is_tls: bool) -> VirtualRegister {
        let addr = self.func.alloc_vreg();
        if is_tls {
            self.emit(MachineInstruction::TlsAddress {
                dst: MachineOperand::Register(MachineRegister::Virtual(addr)),
                symbol: sym.to_string(),
            });
        } else {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(addr)),
                src: MachineOperand::Symbol(sym.to_string()),
            });
        }
        addr
    }

    /// Resolve the single owner a statically typed receiver can reach, when no
    /// subclass of its type overrides the method.
    fn static_method_owner(&self, target: &HirExpr, owners: &[String]) -> Option<String> {
        let mut cls = match self.infer_expr_type(target) {
            Some(HirType::Instance(name) | HirType::Class(name)) => name,
            _ => return None,
        };
        let static_cls = cls.clone();
        let is_subclass_of_static = |c: &str| {
            let mut cur = self.scope.class_parents.get(c);
            while let Some(p) = cur {
                if *p == static_cls {
                    return true;
                }
                cur = self.scope.class_parents.get(p);
            }
            false
        };
        if owners.iter().any(|o| is_subclass_of_static(o)) {
            return None;
        }
        for _ in 0..256 {
            if owners.contains(&cls) {
                return Some(cls);
            }
            cls = self.scope.class_parents.get(&cls)?.clone();
        }
        None
    }

    /// Best-effort class name for the function currently being lowered
    /// (`Dog___ctor__` / `Dog_speak` → `Dog`), used for `super(...)` chaining.
    fn enclosing_class_name(&self) -> Option<String> {
        let fname = &self.func.name;
        let mut best: Option<String> = None;
        let mut consider = |cls: &str| {
            let prefix = format!("{cls}_");
            if fname.starts_with(&prefix)
                && best.as_ref().map(|b| cls.len() > b.len()).unwrap_or(true)
            {
                best = Some(cls.to_string());
            }
        };
        for cls in self.scope.class_parents.keys() {
            consider(cls);
        }
        for cls in self.scope.class_parents.values() {
            consider(cls);
        }
        for owners in self.scope.method_owners.values() {
            for cls in owners {
                consider(cls);
            }
        }
        best
    }

    fn is_super_expr(expr: &HirExpr) -> bool {
        matches!(expr, HirExpr::Super) || matches!(expr, HirExpr::LoadVar(n) if n == "super")
    }

    /// `super(args)` → parent `__ctor__`; `super.m(args)` → parent `m`.
    fn lower_super_call(&mut self, method_name: &str, args: &[HirExpr]) -> Option<VirtualRegister> {
        let cls = self.enclosing_class_name()?;
        let parent = self.scope.class_parents.get(&cls)?.clone();
        let this_reg = if let Some((slot, _)) = self.local_vars.get("this").cloned() {
            let r = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                src: MachineOperand::StackSlot(slot),
            });
            r
        } else {
            return None;
        };
        let mut arg_regs = vec![this_reg];
        let symbol = format!("{parent}_{method_name}");
        let values = self.lower_arguments(args);
        arg_regs.extend(self.coerce_arguments(&symbol, args, &values));
        self.emit_call_with_args(&symbol, &arg_regs);
        if method_name == "__ctor__" {
            self.emit_call_with_args("aot_mark_parent_complete", &[this_reg]);
        }
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
        });
        Some(out)
    }

    /// `obj.m(args)` where user classes (or extends) define `m`: test the
    /// receiver's class tag against each owner, most-derived first, and call
    /// `Owner_m(obj, args)`; anything else goes to the runtime dispatcher.
    fn lower_class_method_call(
        &mut self,
        target: &HirExpr,
        method_name: &str,
        args: &[HirExpr],
        owners: &[String],
    ) -> VirtualRegister {
        // Receiver stays a raw object handle from lowering (re-wrapping via
        // lower_to_handle can break instanceof / field identity).
        let target_reg = self.lower_expression(target);
        let values = self.lower_arguments(args);
        let ret_of = |this: &Self, owner: &str| {
            this.fn_signatures
                .get(&format!("{}_{}", owner, method_name))
                .and_then(|(_, r)| r.clone())
        };
        let all_fp = owners
            .iter()
            .all(|o| is_float_type(ret_of(self, o).as_ref()));
        let out_reg = if all_fp {
            self.func.alloc_fp_vreg()
        } else {
            self.func.alloc_vreg()
        };
        let ret_phys = if all_fp {
            self.fp_return_reg()
        } else {
            self.return_reg()
        };

        if let Some(owner) = self.static_method_owner(target, owners) {
            let symbol = format!("{}_{}", owner, method_name);
            let mut arg_regs = vec![target_reg];
            arg_regs.extend(self.coerce_arguments(&symbol, args, &values));
            self.emit_call_with_args(&symbol, &arg_regs);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            });
            self.write_back_receiver(target, target_reg);
            return out_reg;
        }

        let end_lbl = self.fresh_label("method_end");
        for owner in owners {
            let next_lbl = self.fresh_label("method_next");
            let cls_reg = self.lower_literal(&HirLiteral::String(owner.clone()));
            self.emit_call_with_args("aot_instanceof", &[target_reg, cls_reg]);
            let flag = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(flag)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(flag)),
                rhs: MachineOperand::Immediate(0),
            });
            self.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: next_lbl.clone(),
            });
            let symbol = format!("{}_{}", owner, method_name);
            let mut arg_regs = vec![target_reg];
            arg_regs.extend(self.coerce_arguments(&symbol, args, &values));
            self.emit_call_with_args(&symbol, &arg_regs);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            });
            self.emit(MachineInstruction::Branch {
                target: end_lbl.clone(),
            });
            let next_id = self.func.create_block(&next_lbl);
            self.current_block_id = next_id;
        }

        if all_fp {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                src: MachineOperand::FloatImmediate(0.0),
            });
        } else {
            let target_handle = self.wrap_vreg_to_handle(target, target_reg);
            let handles: Vec<VirtualRegister> = args
                .iter()
                .zip(values.iter())
                .map(|(arg, &r)| self.wrap_vreg_to_handle(arg, r))
                .collect();
            let res = self.emit_runtime_method_call(target_handle, method_name, &handles);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                src: MachineOperand::Register(MachineRegister::Virtual(res)),
            });
        }
        self.emit(MachineInstruction::Branch {
            target: end_lbl.clone(),
        });
        let end_id = self.func.create_block(&end_lbl);
        self.current_block_id = end_id;
        self.write_back_receiver(target, target_reg);
        out_reg
    }

    /// `aot_call_method(target, name, args[], n)` with the boxed result
    /// unboxed to a raw word.
    fn emit_runtime_method_call(
        &mut self,
        target_handle: VirtualRegister,
        method_name: &str,
        handles: &[VirtualRegister],
    ) -> VirtualRegister {
        self.emit_runtime_method_call_ex(target_handle, method_name, handles, true)
    }

    /// Like `emit_runtime_method_call`, but optionally keeps the boxed handle.
    /// NativeFn stdlib namespaces (Math/JSON/…) must keep handles so floats and
    /// objects survive print/assignment without precise return-type info.
    fn emit_runtime_method_call_ex(
        &mut self,
        target_handle: VirtualRegister,
        method_name: &str,
        handles: &[VirtualRegister],
        unbox: bool,
    ) -> VirtualRegister {
        let str_reg = self.lower_literal(&HirLiteral::String(method_name.to_string()));
        let method_handle = self.func.alloc_vreg();
        self.emit_call_with_args("aot_make_string", &[str_reg]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(method_handle)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        let count = handles.len() as i32;
        let size = count.max(1) * 8;
        let slot = self.alloc_stack_slot(size);
        let base_off = -(slot + size);
        let fp_reg = self.frame_pointer_reg();
        for (i, h) in handles.iter().enumerate() {
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Physical(fp_reg),
                    offset: base_off + (i as i32 * 8),
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                size: 8,
            });
        }
        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Immediate((slot + size) as i64),
        });
        let count_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
            src: MachineOperand::Immediate(count as i64),
        });
        self.emit_call_with_args(
            "aot_call_method",
            &[target_handle, method_handle, ptr_reg, count_reg],
        );
        if method_can_fail(method_name) {
            // See `method_can_fail`.
            self.emit_index_error_check();
        }
        let boxed = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        if !unbox {
            return boxed;
        }
        self.emit_call_with_args("aot_unbox", &[boxed]);
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        out
    }

    fn emit_stdlib_ns_method_call(
        &mut self,
        stdlib_mod: NativeStdlibModule,
        target: &HirExpr,
        method_name: &str,
        args: &[HirExpr],
    ) -> VirtualRegister {
        let target_handle = self.lower_to_handle(target);
        let handles = args
            .iter()
            .map(|a| self.lower_to_handle(a))
            .collect::<Vec<_>>();
        // Math/JSON/… keep Float/Bool/Object boxed for print, but must unbox
        // Int so `Math.floor(x) + 1` does not add to a handle tag.
        let result = self.emit_runtime_method_call_ex(
            target_handle,
            method_name,
            &handles,
            /*unbox=*/ false,
        );
        if stdlib_module_keeps_boxed_results(stdlib_mod) {
            self.emit_call_with_args("aot_unbox_int", &[result]);
            let out = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            out
        } else {
            self.emit_call_with_args("aot_unbox", &[result]);
            let out = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            out
        }
    }

    /// `thread.spawn(fn…)` / `Thread.spawn(fn…)` → `adesh_thread_spawn`.
    /// Native JIT closures are not AST `Value::Function`s, so the interpreter
    /// NativeFn path cannot run them; use the same C-ABI helper as `spawn`.
    fn emit_native_thread_spawn(&mut self, callable: &HirExpr) -> VirtualRegister {
        let (fn_reg, arg_reg) = match callable {
            HirExpr::LoadVar(name) if self.module.functions.iter().any(|f| f.name == *name) => {
                let f = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(f)),
                    src: MachineOperand::Symbol(name.clone()),
                });
                let a = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(a)),
                    src: MachineOperand::Immediate(0),
                });
                (f, a)
            }
            other => {
                // Lambdas / closures: code pointer at offset 0 of the closure.
                let closure = self.lower_expression(other);
                let f = self.func.alloc_vreg();
                self.emit(MachineInstruction::Load {
                    dst: MachineOperand::Register(MachineRegister::Virtual(f)),
                    src: MachineOperand::Memory {
                        base: MachineRegister::Virtual(closure),
                        offset: 0,
                        index: None,
                    },
                    size: 8,
                });
                let a = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(a)),
                    src: MachineOperand::Immediate(0),
                });
                (f, a)
            }
        };
        self.emit_call_with_args("adesh_thread_spawn", &[fn_reg, arg_reg]);
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        out
    }

    /// `IO.MemoryWriter` → `MemoryWriter` when the bare class is what HIR owns.
    fn resolve_instance_class_name(&self, cls_name: &str) -> String {
        let known = |name: &str| {
            self.scope.class_parents.contains_key(name)
                || self.scope.class_fields.contains_key(name)
                || self.module.functions.iter().any(|f| {
                    f.name == format!("{name}_init")
                        || f.name == format!("{name}_constructor")
                        || f.name == format!("{name}___ctor__")
                        || f.name == format!("{name}_{name}")
                })
        };
        if known(cls_name) {
            return cls_name.to_string();
        }
        if let Some((_, bare)) = cls_name.rsplit_once('.')
            && known(bare)
        {
            return bare.to_string();
        }
        cls_name.to_string()
    }

    fn emit_net_pack_and_call(
        &mut self,
        symbol: &str,
        first_handle: VirtualRegister,
        args: &[HirExpr],
        unbox_result: bool,
    ) -> VirtualRegister {
        let mut handles = Vec::with_capacity(args.len());
        for arg in args {
            handles.push(self.lower_to_handle(arg));
        }
        let count = handles.len() as i32;
        let size = count.max(1) * 8;
        let slot = self.alloc_stack_slot(size);
        let base_off = -(slot + size);
        let fp_reg = self.frame_pointer_reg();
        for (i, h) in handles.iter().enumerate() {
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Physical(fp_reg),
                    offset: base_off + (i as i32 * 8),
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                size: 8,
            });
        }
        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Immediate((slot + size) as i64),
        });
        let count_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
            src: MachineOperand::Immediate(count as i64),
        });
        self.emit_call_with_args(symbol, &[first_handle, ptr_reg, count_reg]);
        let boxed = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        if unbox_result {
            self.emit_call_with_args("aot_unbox", &[boxed]);
            let out = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            out
        } else {
            boxed
        }
    }

    /// Floats round-trip through a stack slot because memory loads and
    /// stores only move general-purpose registers. On 32-bit targets (`scalar_slot_size == 4`),
    /// load both 32-bit halves so the upper 32 bits of an `f64` are preserved.
    fn emit_global_load(&mut self, sym: &str, is_fp: bool, is_tls: bool) -> VirtualRegister {
        let addr = self.emit_global_addr(sym, is_tls);
        if is_fp && self.scalar_slot_size() == 4 {
            let slot = self.alloc_stack_slot(8);
            let off = -(slot + 8);
            for half in 0..2 {
                let word = self.func.alloc_vreg();
                self.emit(MachineInstruction::Load {
                    dst: MachineOperand::Register(MachineRegister::Virtual(word)),
                    src: MachineOperand::Memory {
                        base: MachineRegister::Virtual(addr),
                        offset: half * 4,
                        index: None,
                    },
                    size: 4,
                });
                self.emit(MachineInstruction::Store {
                    dst: MachineOperand::StackSlot(off + half * 4),
                    src: MachineOperand::Register(MachineRegister::Virtual(word)),
                    size: 4,
                });
            }
            let fp = self.func.alloc_fp_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fp)),
                src: MachineOperand::StackSlot(off),
            });
            return fp;
        }
        let raw = self.func.alloc_vreg();
        let is_wide_avr = self.has_legalized_32bit()
            && self
                .scope
                .globals
                .values()
                .any(|(s, ty, _)| s == sym && matches!(ty, Some(HirType::I32 | HirType::U32)));
        let word_bytes = if is_wide_avr {
            self.func.set_vreg_width(raw, 4);
            4
        } else {
            self.scalar_slot_size() as u8
        };
        self.emit(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(raw)),
            src: MachineOperand::Memory {
                base: MachineRegister::Virtual(addr),
                offset: 0,
                index: None,
            },
            size: word_bytes,
        });
        if !is_fp {
            return raw;
        }
        let slot = self.alloc_stack_slot(8);
        let off = -(slot + 8);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(off),
            src: MachineOperand::Register(MachineRegister::Virtual(raw)),
        });
        let fp = self.func.alloc_fp_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(fp)),
            src: MachineOperand::StackSlot(off),
        });
        fp
    }

    fn emit_global_store(&mut self, sym: &str, val: VirtualRegister, is_tls: bool) {
        if self.func.vreg_class(val) == RegisterClass::Float && self.scalar_slot_size() == 4 {
            let slot = self.alloc_stack_slot(8);
            let off = -(slot + 8);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(off),
                src: MachineOperand::Register(MachineRegister::Virtual(val)),
            });
            let addr = self.emit_global_addr(sym, is_tls);
            for half in 0..2 {
                let word = self.func.alloc_vreg();
                self.emit(MachineInstruction::Load {
                    dst: MachineOperand::Register(MachineRegister::Virtual(word)),
                    src: MachineOperand::StackSlot(off + half * 4),
                    size: 4,
                });
                self.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Virtual(addr),
                        offset: half * 4,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(word)),
                    size: 4,
                });
            }
            return;
        }
        let raw = if self.func.vreg_class(val) == RegisterClass::Float {
            let slot = self.alloc_stack_slot(8);
            let off = -(slot + 8);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(off),
                src: MachineOperand::Register(MachineRegister::Virtual(val)),
            });
            let raw = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(raw)),
                src: MachineOperand::StackSlot(off),
            });
            raw
        } else {
            val
        };
        let addr = self.emit_global_addr(sym, is_tls);
        let word_bytes = if self.has_legalized_32bit() && self.func.vreg_width(raw, 2) == 4 {
            4
        } else {
            self.scalar_slot_size() as u8
        };
        self.emit(MachineInstruction::Store {
            dst: MachineOperand::Memory {
                base: MachineRegister::Virtual(addr),
                offset: 0,
                index: None,
            },
            src: MachineOperand::Register(MachineRegister::Virtual(raw)),
            size: word_bytes,
        });
    }

    fn refine_null_local_type(&mut self, name: &str, new_type: Option<HirType>) {
        let was_null = self
            .local_vars
            .get(name)
            .is_some_and(|(_, ty)| matches!(ty.as_ref(), Some(HirType::Null)));
        let Some(new_type) = new_type.filter(|ty| !matches!(ty, HirType::Null)) else {
            return;
        };
        if !was_null {
            return;
        }

        if let Some((_, ty)) = self.local_vars.get_mut(name) {
            *ty = Some(new_type.clone());
        }
        if let Some((_, ty)) = self
            .var_scopes
            .iter_mut()
            .rev()
            .find_map(|scope| scope.get_mut(name))
        {
            *ty = Some(new_type);
        }
    }

    /// Enter a block scope and open a matching runtime tracked-allocation frame.
    pub fn push_var_scope(&mut self) {
        self.var_scopes.push(HashMap::new());
        self.var_scope_order.push(Vec::new());
        self.enter_tracked_scope();
    }

    /// Exit a block scope: drop declarations made inside in deterministic LIFO order,
    /// exit the tracked-allocation frame, and restore the nearest enclosing binding
    /// for shadowed names.
    pub fn pop_var_scope(&mut self) {
        let popped = self.var_scopes.pop().unwrap_or_default();
        let order = self.var_scope_order.pop().unwrap_or_default();
        for name in order.iter().rev() {
            if let Some((slot, ty)) = popped.get(name) {
                let is_param = self.param_names.contains(name);
                if is_param && !is_callee_owned_shared_param(ty.as_ref()) {
                    continue;
                }
                self.emit_release_local(ty.as_ref(), *slot);
            }
        }
        self.exit_tracked_scope();
        for (name, _) in popped {
            let restored = self
                .var_scopes
                .iter()
                .rev()
                .find_map(|scope| scope.get(&name).cloned());
            match restored {
                Some((slot, ty)) => {
                    self.local_vars.insert(name, (slot, ty));
                }
                None => {
                    self.local_vars.remove(&name);
                }
            }
        }
    }

    /// Clean up all composite runtime handles in deterministic LIFO declaration
    /// order, except optionally one variable being transferred (returned) out.
    pub fn cleanup_all_local_handles(&mut self, except_name: Option<&str>) {
        let mut seen = HashSet::new();
        let mut handles: Vec<(i32, Option<HirType>)> = Vec::new();
        for (scope, order) in self
            .var_scopes
            .iter()
            .zip(self.var_scope_order.iter())
            .rev()
        {
            for name in order.iter().rev() {
                if !seen.insert(name.clone()) {
                    continue;
                }
                if except_name == Some(name.as_str()) {
                    continue;
                }
                if let Some((slot, ty)) = scope.get(name)
                    && self.is_owned_handle_type(ty.as_ref())
                {
                    if self.param_names.contains(name) && !is_callee_owned_shared_param(ty.as_ref())
                    {
                        continue;
                    }
                    handles.push((*slot, ty.clone()));
                }
            }
        }

        for (slot, ty) in handles {
            self.emit_release_local(ty.as_ref(), slot);
        }
    }

    /// Materialize an immediate into a fresh virtual register.
    fn emit_imm_vreg(&mut self, imm: i64) -> VirtualRegister {
        let reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(reg)),
            src: MachineOperand::Immediate(imm),
        });
        reg
    }

    /// Open a runtime tracked scope (`adesh_rt_scope_enter`) and push its id.
    fn enter_tracked_scope(&mut self) {
        if !self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            return;
        }
        let scope_id = self.next_tracked_scope_id;
        self.next_tracked_scope_id = self.next_tracked_scope_id.wrapping_add(1).max(1);
        let start = self.current_block_len();
        let id_reg = self.emit_imm_vreg(scope_id);
        let symbol = if self.target.architecture == Architecture::X86 {
            "adesh_rt_scope_enter_i686"
        } else {
            "adesh_rt_scope_enter"
        };
        self.emit_call_with_args(symbol, &[id_reg]);
        self.record_scope_call_range(start);
        self.tracked_scope_stack.push(scope_id);
    }

    fn current_block_len(&self) -> usize {
        self.func
            .blocks
            .iter()
            .find(|b| b.id == self.current_block_id)
            .map_or(0, |b| b.instructions.len())
    }

    fn record_scope_call_range(&mut self, start: usize) {
        let end = self.current_block_len();
        if end > start {
            self.scope_call_ranges
                .push((self.current_block_id as u32, start, end));
        }
    }

    /// Drop the scope enter/exit brackets from a function that attaches nothing
    /// to its scopes. Only the two calls below do so: every other function that
    /// allocates in a scope opens one of its own, and handles are released one
    /// by one. This also keeps scalar functions freestanding (no runtime archive
    /// pulled into static links).
    pub fn strip_unneeded_tracked_scopes(&mut self) {
        if self.scope_call_ranges.is_empty() {
            return;
        }
        let uses_scopes = self
            .func
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .any(|inst| {
                matches!(inst, MachineInstruction::Call { target: MachineOperand::Symbol(name), .. }
                    if name == "adesh_rt_alloc_tracked" || name == "adesh_rt_alloc_scoped_closure")
            });
        if uses_scopes {
            return;
        }
        let mut ranges = std::mem::take(&mut self.scope_call_ranges);
        ranges.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
        for (block_id, start, end) in ranges {
            if let Some(block) = self
                .func
                .blocks
                .iter_mut()
                .find(|b| b.id as u32 == block_id)
            {
                if end <= block.instructions.len() {
                    block.instructions.drain(start..end);
                }
            }
        }
    }

    /// Label of a block that throws `message` from the current state, and
    /// whether the caller still has to emit that block.
    pub(super) fn cold_error_label(&mut self, message: &str) -> (String, bool) {
        // Only with native unwinding does the block depend on nothing but the
        // landing pad: otherwise it runs the pending defers itself.
        let shareable = self.uses_native_unwind()
            && self.coro_frame_slot.is_none()
            && !self.in_eh_landing_pad
            && self.promoted_slots.is_empty();
        if !shareable {
            return (self.fresh_label("cold_error"), true);
        }
        let key = (
            message.to_string(),
            self.ensure_eh_landing_pad_for_current_state(),
        );
        if let Some(label) = self.cold_error_labels.get(&key) {
            return (label.clone(), false);
        }
        let label = self.fresh_label("cold_error");
        self.cold_error_labels.insert(key, label.clone());
        (label, true)
    }

    fn uses_native_unwind(&self) -> bool {
        self.scope.enable_native_unwind
            && matches!(
                self.target.operating_system,
                OperatingSystem::Linux | OperatingSystem::Windows
            )
            && self.target.architecture == Architecture::X86_64
            && self
                .target
                .arch_descriptor()
                .runtime_capabilities
                .exceptions
    }

    /// Cooperative-exception AOT targets record a `throw` in a per-thread slot and
    /// return normally, so an exception that no `try` consumed would let the
    /// process exit 0. The entry function ends the run non-zero instead.
    fn emit_uncaught_exception_exit(&mut self) {
        if self.scope.enable_native_unwind
            && !self.uses_native_unwind()
            && self.try_stack.is_empty()
            && !self.is_lambda_body
            && self
                .target
                .arch_descriptor()
                .runtime_capabilities
                .exceptions
        {
            self.emit_call_with_args("adesh_rt_exit_if_uncaught", &[]);
        }
    }

    fn is_non_throwing_runtime_helper(symbol: &str) -> bool {
        matches!(
            symbol,
            "adesh_rt_scope_enter"
                | "adesh_rt_scope_enter_i686"
                | "adesh_rt_scope_exit"
                | "adesh_rt_scope_exit_i686"
                | "adesh_rt_alloc_tracked"
                | "adesh_rt_free_tracked"
                | "adesh_rt_arc_new"
                | "adesh_rt_arc_clone"
                | "adesh_rt_arc_drop"
                | "adesh_rt_arc_get"
                | "adesh_rt_arc_set"
                | "adesh_rt_arc_strong_count"
                | "adesh_rt_arc_weak_count"
                | "adesh_rt_weak_new"
                | "adesh_rt_weak_clone"
                | "adesh_rt_weak_drop"
                | "aot_release_handle"
                | "aot_finish_class_object"
                | "aot_abort_class_if_exception"
                | "aot_mark_parent_complete"
                | "aot_register_class_drop"
                | "aot_has_exception"
                | "aot_get_exception"
                | "aot_clear_exception"
                | "adesh_rt_exit_if_uncaught"
                | "adesh_rt_unwind_catch_enter"
                | "adesh_rt_unwind_cleanup_enter"
                | "adesh_rt_unwind_cleanup_exit"
                | "adesh_rt_unwind_resume"
                | "adesh_rt_validate_ptr"
                | "adesh_rt_enum_check_tag"
                | "adesh_rt_f64_to_i64"
                | "adesh_rt_f64_to_u64"
                | "adesh_rt_f32_to_i64"
                | "adesh_rt_f32_to_u64"
        ) || symbol.starts_with("aot_pgo_")
    }

    fn snapshot_owned_locals(&self, scope_mark: usize) -> Vec<EhOwnedLocal> {
        let mut owned = Vec::new();
        for (scope, order) in self
            .var_scopes
            .iter()
            .zip(self.var_scope_order.iter())
            .skip(scope_mark)
            .rev()
        {
            for name in order.iter().rev() {
                if let Some((slot, ty)) = scope.get(name)
                    && self.is_owned_handle_type(ty.as_ref())
                {
                    if self.param_names.contains(name) && !is_callee_owned_shared_param(ty.as_ref())
                    {
                        continue;
                    }
                    let release_sym = match ty.as_ref() {
                        Some(HirType::Shared(_)) => "adesh_rt_arc_drop",
                        Some(HirType::Weak(_)) => "adesh_rt_weak_drop",
                        _ => "aot_release_handle",
                    };
                    owned.push(EhOwnedLocal {
                        slot: *slot,
                        release_sym,
                    });
                }
            }
        }
        owned
    }

    fn ensure_eh_landing_pad_for_current_state(&mut self) -> Option<String> {
        let (kind, defer_mark, scope_mark, tracked_mark, catch_body_label, catch_err_slot) =
            if let Some(try_ctx) = self.try_stack.last() {
                (
                    MachineEhKind::Catch,
                    try_ctx.defer_mark,
                    try_ctx.scope_mark,
                    try_ctx.tracked_mark,
                    Some(try_ctx.catch_body_label.clone()),
                    Some(try_ctx.catch_err_slot),
                )
            } else {
                (MachineEhKind::Cleanup, 0, 0, 0, None, None)
            };

        let defers: Vec<HirStmt> = self.defer_stack.get(defer_mark..).unwrap_or(&[]).to_vec();
        let defer_ids: Vec<u64> = self.defer_ids.get(defer_mark..).unwrap_or(&[]).to_vec();
        let owned_locals = self.snapshot_owned_locals(scope_mark);
        let tracked_scope_ids: Vec<i64> = if self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            self.tracked_scope_stack
                .iter()
                .skip(tracked_mark)
                .rev()
                .copied()
                .collect()
        } else {
            Vec::new()
        };

        if kind == MachineEhKind::Cleanup
            && defers.is_empty()
            && owned_locals.is_empty()
            && tracked_scope_ids.is_empty()
        {
            return None;
        }

        let cache_key = (
            kind as u8,
            defer_ids,
            owned_locals.clone(),
            tracked_scope_ids.clone(),
            catch_body_label.clone(),
        );
        if let Some(existing) = self.eh_pad_cache.get(&cache_key) {
            return Some(existing.clone());
        }

        let label = format!(
            "__eh_{}_{}_{}",
            self.func.name,
            if kind == MachineEhKind::Catch {
                "catch"
            } else {
                "cleanup"
            },
            self.eh_pad_counter
        );
        self.eh_pad_counter += 1;
        self.eh_pad_cache.insert(cache_key, label.clone());
        self.eh_landing_pad_jobs.push(EhLandingPadJob {
            label: label.clone(),
            kind,
            defers,
            owned_locals,
            tracked_scope_ids,
            catch_body_label,
            catch_err_slot,
        });
        Some(label)
    }

    fn prepare_eh_for_call(&mut self, symbol: Option<&str>) {
        if !self.uses_native_unwind() || self.in_eh_landing_pad {
            return;
        }
        if let Some(sym) = symbol
            && Self::is_non_throwing_runtime_helper(sym)
        {
            return;
        }
        let needed_lpad = self.ensure_eh_landing_pad_for_current_state();
        let cur_lpad = self
            .func
            .blocks
            .iter()
            .find(|b| b.id == self.current_block_id)
            .and_then(|b| b.eh_landing_pad.clone());
        if cur_lpad == needed_lpad {
            return;
        }
        if self.current_block_len() == 0 {
            if let Some(block) = self
                .func
                .blocks
                .iter_mut()
                .find(|b| b.id == self.current_block_id)
            {
                block.eh_landing_pad = needed_lpad;
            }
            return;
        }
        let cont_lbl = self.fresh_label("eh_seg");
        self.emit(MachineInstruction::Branch {
            target: cont_lbl.clone(),
        });
        let cont_id = self.func.create_block(&cont_lbl);
        self.current_block_id = cont_id;
        if let Some(block) = self
            .func
            .blocks
            .iter_mut()
            .find(|b| b.id == self.current_block_id)
        {
            block.eh_landing_pad = needed_lpad;
        }
    }

    pub fn finalize_eh_landing_pads(&mut self) {
        self.sink_cold_blocks();
        if self.eh_landing_pad_jobs.is_empty() {
            return;
        }
        let scopes_stripped = self.scope_call_ranges.is_empty();
        let jobs = std::mem::take(&mut self.eh_landing_pad_jobs);
        let prev_in_lpad = self.in_eh_landing_pad;
        let saved_try_stack = std::mem::take(&mut self.try_stack);
        self.in_eh_landing_pad = true;

        let mut pruned_labels: HashSet<String> = HashSet::new();
        for mut job in jobs {
            if scopes_stripped {
                job.tracked_scope_ids.clear();
            }
            let has_cleanup = !job.defers.is_empty()
                || !job.owned_locals.is_empty()
                || !job.tracked_scope_ids.is_empty();
            if job.kind == MachineEhKind::Cleanup && !has_cleanup {
                pruned_labels.insert(job.label);
                continue;
            }

            let lpad_id = self.func.create_block(&job.label);
            if let Some(block) = self.func.blocks.iter_mut().find(|b| b.id == lpad_id) {
                block.is_landing_pad = true;
            }
            self.func
                .eh_landing_pads
                .insert(job.label.clone(), job.kind);
            self.current_block_id = lpad_id;

            let exc_slot = -(self.alloc_stack_slot(8) + 8);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(exc_slot),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });

            if has_cleanup {
                self.emit_call_with_args("adesh_rt_unwind_cleanup_enter", &[]);
                // Snapshot owned handles into vregs *before* running defers so a
                // smashed RSP/RBP during defer calls cannot prevent ARC drops.
                let mut owned_regs: Vec<(VirtualRegister, &'static str, i32)> = Vec::new();
                for owned in &job.owned_locals {
                    let vreg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                        src: MachineOperand::StackSlot(owned.slot),
                    });
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(owned.slot),
                        src: MachineOperand::Immediate(0),
                    });
                    owned_regs.push((vreg, owned.release_sym, owned.slot));
                }
                for stmt in job.defers.iter().rev() {
                    self.lower_statement(stmt);
                }
                for (vreg, release_sym, _slot) in &owned_regs {
                    self.emit_call_with_args(release_sym, &[*vreg]);
                }
                let exit_sym = if self.target.architecture == Architecture::X86 {
                    "adesh_rt_scope_exit_i686"
                } else {
                    "adesh_rt_scope_exit"
                };
                for scope_id in &job.tracked_scope_ids {
                    let id_reg = self.emit_imm_vreg(*scope_id);
                    self.emit_call_with_args(exit_sym, &[id_reg]);
                }
            }

            match job.kind {
                MachineEhKind::Cleanup => {
                    let exc_vreg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(exc_vreg)),
                        src: MachineOperand::StackSlot(exc_slot),
                    });
                    self.emit_call_with_args("adesh_rt_unwind_resume", &[exc_vreg]);
                    self.emit(MachineInstruction::Return);
                }
                MachineEhKind::Catch => {
                    if has_cleanup {
                        self.emit_call_with_args("adesh_rt_unwind_cleanup_exit", &[]);
                    }
                    let exc_vreg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(exc_vreg)),
                        src: MachineOperand::StackSlot(exc_slot),
                    });
                    self.emit_call_with_args("adesh_rt_unwind_catch_enter", &[exc_vreg]);
                    let catch_err_slot = job
                        .catch_err_slot
                        .expect("catch landing pad missing catch_err_slot");
                    let catch_body_label = job
                        .catch_body_label
                        .expect("catch landing pad missing catch_body_label");
                    self.emit_store_unboxed_exception_payload(catch_err_slot);
                    self.emit(MachineInstruction::Branch {
                        target: catch_body_label,
                    });
                }
            }
        }

        if !pruned_labels.is_empty() {
            for block in &mut self.func.blocks {
                if block
                    .eh_landing_pad
                    .as_ref()
                    .is_some_and(|l| pruned_labels.contains(l))
                {
                    block.eh_landing_pad = None;
                }
            }
        }

        self.try_stack = saved_try_stack;
        self.in_eh_landing_pad = prev_in_lpad;
    }

    /// Close the innermost tracked scope if one is active.
    fn exit_tracked_scope(&mut self) {
        if !self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            self.tracked_scope_stack.pop();
            return;
        }
        let Some(scope_id) = self.tracked_scope_stack.pop() else {
            return;
        };
        let start = self.current_block_len();
        let id_reg = self.emit_imm_vreg(scope_id);
        let symbol = if self.target.architecture == Architecture::X86 {
            "adesh_rt_scope_exit_i686"
        } else {
            "adesh_rt_scope_exit"
        };
        self.emit_call_with_args(symbol, &[id_reg]);
        self.record_scope_call_range(start);
    }

    /// Emit cleanup (local handle release + `adesh_rt_scope_exit`) for scopes
    /// above `mark` without mutating `var_scopes`, `local_vars`, or
    /// `tracked_scope_stack`. Control-flow exits (`break`/`continue`/`throw`/`return`)
    /// live inside structured blocks whose sibling paths continue lowering after
    /// the branch, so draining compile-time stacks there would corrupt subsequent
    /// statements.
    fn emit_exit_scopes_down_to_non_destructive(&mut self, mark: usize, except_var: Option<&str>) {
        let mut skipped_except = false;
        let scopes_to_release: Vec<Vec<(i32, Option<HirType>)>> = self
            .var_scopes
            .iter()
            .zip(self.var_scope_order.iter())
            .skip(mark)
            .rev()
            .map(|(scope, order)| {
                let mut items: Vec<(i32, Option<HirType>)> = Vec::new();
                for name in order.iter().rev() {
                    if !skipped_except && except_var == Some(name.as_str()) {
                        skipped_except = true;
                        continue;
                    }
                    if let Some((slot, ty)) = scope.get(name)
                        && self.is_owned_handle_type(ty.as_ref())
                    {
                        if self.param_names.contains(name)
                            && !is_callee_owned_shared_param(ty.as_ref())
                        {
                            continue;
                        }
                        items.push((*slot, ty.clone()));
                    }
                }
                items
            })
            .collect();

        for scope_items in scopes_to_release {
            for (slot, ty) in scope_items {
                self.emit_release_local(ty.as_ref(), slot);
            }
        }

        if !self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            return;
        }
        let scope_ids: Vec<i64> = self
            .tracked_scope_stack
            .iter()
            .skip(mark)
            .rev()
            .copied()
            .collect();
        let symbol = if self.target.architecture == Architecture::X86 {
            "adesh_rt_scope_exit_i686"
        } else {
            "adesh_rt_scope_exit"
        };
        for scope_id in scope_ids {
            let start = self.current_block_len();
            let id_reg = self.emit_imm_vreg(scope_id);
            self.emit_call_with_args(symbol, &[id_reg]);
            self.record_scope_call_range(start);
        }
    }

    /// Exit every tracked scope entered after `mark`, releasing composite
    /// locals declared in those frames without corrupting compile-time stacks.
    /// Used by `break`/`continue`/`throw`.
    fn abandon_tracked_scopes_down_to(&mut self, mark: usize) {
        self.emit_exit_scopes_down_to_non_destructive(mark, None);
    }

    /// Exit every remaining tracked scope (function epilogue / fallthrough).
    fn exit_all_tracked_scopes(&mut self) {
        while !self.tracked_scope_stack.is_empty() {
            self.exit_tracked_scope();
        }
    }

    /// POD value structs (`pod_layouts`) live on the stack / in registers rather
    /// than on the tracked runtime heap, so they must not be passed to
    /// `aot_release_handle`.
    fn is_owned_handle_type(&self, ty: Option<&HirType>) -> bool {
        match ty {
            Some(HirType::Class(name)) if self.pod_layouts.contains_key(name) => false,
            _ => is_composite_handle_type(ty),
        }
    }

    /// Release one local stack slot according to its HIR type and immediately
    /// zero the slot to prevent duplicate destruction on any control-flow path.
    fn emit_release_local(&mut self, ty: Option<&HirType>, slot: i32) {
        if !self.is_owned_handle_type(ty) {
            return;
        }
        let vreg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(vreg)),
            src: MachineOperand::StackSlot(slot),
        });
        match ty {
            Some(HirType::Shared(_)) => {
                self.emit_call_with_args("adesh_rt_arc_drop", &[vreg]);
            }
            Some(HirType::Weak(_)) => {
                self.emit_call_with_args("adesh_rt_weak_drop", &[vreg]);
            }
            Some(HirType::Instance(_) | HirType::Class(_)) => {
                // Runtime teardown runs the derived-then-base destructor chain
                // and destroys initialized fields exactly once.
                self.emit_call_with_args("aot_release_handle", &[vreg]);
            }
            _ => {
                self.emit_call_with_args("aot_release_handle", &[vreg]);
            }
        }
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(slot),
            src: MachineOperand::Immediate(0),
        });
    }

    /// Heap-allocate `size_reg` bytes under the active tracked scope.
    fn emit_tracked_alloc(&mut self, size_reg: VirtualRegister) {
        let meta = self.emit_imm_vreg(0);
        self.emit_call_with_args("adesh_rt_alloc_tracked", &[size_reg, meta]);
    }

    /// Allocate a fixed-size local buffer in the current native stack frame.
    /// This is used only when HIR escape analysis proves that the allocation
    /// cannot be returned, captured, passed to an unknown call, stored in a
    /// heap value, or explicitly freed.
    fn emit_stack_alloc(&mut self, size: i32) -> VirtualRegister {
        let bytes = size.max(1).saturating_add(7) / 8 * 8;
        let slot = self.alloc_stack_slot(bytes);
        let ptr = self.func.alloc_vreg();
        let fp = self.frame_pointer_reg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr)),
            src: MachineOperand::Register(MachineRegister::Physical(fp)),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr)),
            src: MachineOperand::Immediate((slot + bytes) as i64),
        });
        self.func.mark_noalias(ptr);
        ptr
    }

    /// Free a pointer previously returned by `emit_tracked_alloc`.
    fn emit_tracked_free(&mut self, ptr_reg: VirtualRegister) {
        let meta = self.emit_imm_vreg(0);
        self.emit_call_with_args("adesh_rt_free_tracked", &[ptr_reg, meta]);
    }

    /// Lower a nested function (class method / function statement / extend
    /// method) with the module-wide signature map plus its own signature, so
    /// cross-function float returns and typed args resolve identically to
    /// top-level functions. Previously these lowered with a signature map
    /// containing only themselves.
    pub fn lower_nested_function(&mut self, func: &HirFunction) {
        let mut sigs = self.fn_signatures.clone();
        let param_tys = func
            .params
            .iter()
            .map(|(_, ty, _)| ty.clone().unwrap_or(HirType::Int))
            .collect();
        sigs.insert(
            func.name.clone(),
            (param_tys, sig_ret_type(&func.ret_type, &func.body)),
        );
        let mut rest = self.rest_functions.clone();
        if let Some((last, _, _)) = func.params.last()
            && last.starts_with("...")
        {
            rest.insert(func.name.clone(), func.params.len() - 1);
        }
        let enclosing = self.locals_for_nested();
        lower_hir_function_inner(
            func,
            self.module,
            self.target,
            &sigs,
            &self.variant_tags,
            &self.module_aliases,
            &self.diagnostics,
            enclosing,
            &rest,
            &self.foreign_param_types,
            &self.foreign_variadic,
            &self.pod_layouts,
            &self.scope,
            &[],
        );
    }

    pub fn lower_literal(&mut self, lit: &HirLiteral) -> VirtualRegister {
        match lit {
            HirLiteral::Float(f) | HirLiteral::F64(f) => {
                let out_reg = self.func.alloc_fp_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::FloatImmediate(*f),
                });
                return out_reg;
            }
            HirLiteral::F32(f) => {
                let out_reg = self.func.alloc_fp_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(f.to_bits() as u32 as i64),
                });
                return out_reg;
            }
            _ => {}
        }
        let out_reg = self.func.alloc_vreg();
        match lit {
            HirLiteral::Int(n) => {
                if self.target.architecture == Architecture::X86
                    && !(i32::MIN as i64..=i32::MAX as i64).contains(n)
                {
                    self.unsupported("natural integer literals outside i32 on i686");
                }
                if self.target.architecture == Architecture::I8086 {
                    if !(i32::MIN as i64..=u32::MAX as i64).contains(n) {
                        self.unsupported("integer literals outside 32-bit range on 16-bit i8086");
                    }
                    if !(i16::MIN as i64..=u16::MAX as i64).contains(n) {
                        self.func.set_vreg_width(out_reg, 4);
                    }
                }
                if self.is_avr() {
                    if !(i32::MIN as i64..=u32::MAX as i64).contains(n) {
                        self.unsupported("integer literals outside 32-bit range on 8-bit AVR");
                    }
                    if !(i16::MIN as i64..=u16::MAX as i64).contains(n) {
                        self.func.set_vreg_width(out_reg, 4);
                    }
                }
                if self.is_dsp56000() {
                    if !(i32::MIN as i64..=u32::MAX as i64).contains(n) {
                        self.unsupported(
                            "integer literals outside 32-bit range on 24-bit DSP56000",
                        );
                    }
                    if !(-(1 << 23)..=(1 << 24) - 1).contains(n) {
                        self.func.set_vreg_width(out_reg, 4);
                    }
                }
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n),
                });
            }
            HirLiteral::I8(n) => {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::I16(n) => {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::I32(n) => {
                if self.has_legalized_32bit() {
                    self.func.set_vreg_width(out_reg, 4);
                }
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::I64(n) => {
                if self.target.architecture == Architecture::X86 {
                    self.unsupported("64-bit integer operations and values on i686");
                }
                if self.target.architecture == Architecture::I8086 {
                    self.unsupported("64-bit integer operations and values on i8086");
                }
                if self.is_avr() {
                    self.unsupported(
                        "64-bit integer operations and values on 8-bit AVR ATmega328P",
                    );
                }
                if self.is_dsp56000() {
                    self.unsupported("64-bit integer operations and values on 24-bit DSP56000");
                }
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n),
                });
            }
            HirLiteral::U8(n) => {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::U16(n) => {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::U32(n) => {
                if self.has_legalized_32bit() {
                    self.func.set_vreg_width(out_reg, 4);
                }
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::U64(n) => {
                if self.target.architecture == Architecture::X86 {
                    self.unsupported("64-bit integer operations and values on i686");
                }
                if self.target.architecture == Architecture::I8086 {
                    self.unsupported("64-bit integer operations and values on i8086");
                }
                if self.is_avr() {
                    self.unsupported(
                        "64-bit integer operations and values on 8-bit AVR ATmega328P",
                    );
                }
                if self.is_dsp56000() {
                    self.unsupported("64-bit integer operations and values on 24-bit DSP56000");
                }
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*n as i64),
                });
            }
            HirLiteral::Bool(b) => {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(if *b { 1 } else { 0 }),
                });
            }
            HirLiteral::String(s) => {
                let str_idx = self.module.add_string(s);
                let sym_name = format!("__str_{}", str_idx);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Symbol(sym_name),
                });
            }
            HirLiteral::Char(c) => {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(*c as i64),
                });
            }
            HirLiteral::BigInt(bi) => {
                let reg = self.emit_bigint_literal(bi);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Virtual(reg)),
                });
            }
            HirLiteral::Null => {
                self.emit_call_with_args("aot_make_null", &[]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
            }
            HirLiteral::U128(n) => {
                // u128/i128 exceed the 64-bit machine word; truncate loudly
                // rather than silently emitting 0.
                if *n > u64::MAX as u128 {
                    self.emit_abort_with_msg("panic: u128 literal exceeds 64-bit word");
                }
                let val = (*n as u64) as i64;
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(val),
                });
            }
            HirLiteral::I128(n) => {
                if *n > i64::MAX as i128 || *n < i64::MIN as i128 {
                    self.emit_abort_with_msg("panic: i128 literal exceeds 64-bit word");
                }
                let val = *n as i64;
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(val),
                });
            }
            _ => {
                self.unsupported(format!("literal `{}`", hir_variant_name(lit)));
                self.emit_abort_with_msg("panic: unsupported literal in native backend");
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(0),
                });
            }
        }
        out_reg
    }

    /// Lower a match whose arms are integer literals (plus an optional final
    /// catch-all) through `SwitchLowering`, which picks a compare chain or a
    /// balanced binary search tree for sparse values.
    fn lower_int_switch_match(
        &mut self,
        target_reg: VirtualRegister,
        arms: &[(HirPattern, HirExpr)],
        cases: &[(i64, usize)],
        default_arm: Option<usize>,
        out_reg: VirtualRegister,
        match_end_lbl: &str,
    ) {
        let body_lbls: Vec<String> = arms
            .iter()
            .map(|_| self.fresh_label("match_body"))
            .collect();
        let nomatch_lbl = self.fresh_label("match_nomatch");
        let default_lbl = default_arm.map_or_else(|| nomatch_lbl.clone(), |i| body_lbls[i].clone());
        let switch_cases = cases
            .iter()
            .map(|&(value, arm)| SwitchCase {
                value,
                target_label: body_lbls[arm].clone(),
            })
            .collect();
        let strategy = SwitchLowering::select_strategy(switch_cases, default_lbl);
        SwitchLowering::lower_switch(
            self.func,
            self.current_block_id as usize,
            target_reg,
            strategy,
        );

        for ((pattern, arm_expr), lbl) in arms.iter().zip(&body_lbls) {
            let body_id = self.func.create_block(lbl);
            self.current_block_id = body_id;
            self.bind_pattern_variables(pattern, target_reg);
            let arm_res = self.lower_expression(arm_expr);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                src: MachineOperand::Register(MachineRegister::Virtual(arm_res)),
            });
            self.emit(MachineInstruction::Branch {
                target: match_end_lbl.to_string(),
            });
        }

        let nomatch_id = self.func.create_block(&nomatch_lbl);
        self.current_block_id = nomatch_id;
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
            src: MachineOperand::Immediate(0),
        });
        let end_id = self.func.create_block(match_end_lbl);
        self.current_block_id = end_id;
    }

    pub fn lower_pattern_check(
        &mut self,
        target_reg: &VirtualRegister,
        pattern: &HirPattern,
        match_lbl: &str,
        fail_lbl: &str,
    ) {
        match pattern {
            HirPattern::Wildcard | HirPattern::Variable(_) => {
                self.emit(MachineInstruction::Branch {
                    target: match_lbl.to_string(),
                });
            }
            HirPattern::Literal(lit) => {
                let lit_reg = self.lower_literal(lit);
                // Typed scalar scrutinees (and freestanding targets) keep a raw
                // machine compare so static ELF links that omit the dynamic
                // runtime stay freestanding. String/float / untyped-handle
                // scrutinees still need `aot_value_eq` below.
                let lit_is_raw_scalar = matches!(
                    lit,
                    HirLiteral::Int(_)
                        | HirLiteral::I8(_)
                        | HirLiteral::I16(_)
                        | HirLiteral::I32(_)
                        | HirLiteral::I64(_)
                        | HirLiteral::U8(_)
                        | HirLiteral::U16(_)
                        | HirLiteral::U32(_)
                        | HirLiteral::U64(_)
                        | HirLiteral::Bool(_)
                        | HirLiteral::Char(_)
                        | HirLiteral::Null
                );
                let typed_raw_scrutinee = self
                    .match_scrutinee_handle
                    .as_ref()
                    .is_some_and(|(raw, _)| *raw == *target_reg);
                if lit_is_raw_scalar
                    && (typed_raw_scrutinee
                        || !self
                            .target
                            .arch_descriptor()
                            .runtime_capabilities
                            .allocation)
                {
                    self.emit(MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(*target_reg)),
                        rhs: MachineOperand::Register(MachineRegister::Virtual(lit_reg)),
                    });
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Equal,
                        target: match_lbl.to_string(),
                    });
                    self.emit(MachineInstruction::Branch {
                        target: fail_lbl.to_string(),
                    });
                    return;
                }

                // Untyped / handle scrutinees: compare through the boxed
                // handle prepared by the enclosing `match` (if any).
                let mut cmp_target = match self.match_scrutinee_handle {
                    Some((raw, handle)) if raw == *target_reg => handle,
                    _ => *target_reg,
                };
                // Bool literal vs a scrutinee whose static type was not
                // inferred: `aot_make_bool` is idempotent on boxed Bools and
                // boxes raw 0/1 words, so the comparison is always Bool-vs-Bool.
                if matches!(lit, HirLiteral::Bool(_)) && cmp_target == *target_reg {
                    let boxed = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_bool", &[*target_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    cmp_target = boxed;
                }
                let lit_handle = match lit {
                    HirLiteral::Float(_) | HirLiteral::F64(_) => {
                        let h = self.func.alloc_vreg();
                        self.emit_box_float_call("aot_make_f64", lit_reg, false);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        h
                    }
                    HirLiteral::F32(_) => {
                        let h = self.func.alloc_vreg();
                        self.emit_box_float_call("aot_make_f32", lit_reg, true);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        h
                    }
                    HirLiteral::String(_) => {
                        let h = self.func.alloc_vreg();
                        self.emit_call_with_args("aot_make_string", &[lit_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        h
                    }
                    HirLiteral::Bool(_) => {
                        let h = self.func.alloc_vreg();
                        self.emit_call_with_args("aot_make_bool", &[lit_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        h
                    }
                    // Ints / null / chars: `aot_value_eq` unpacks raw words.
                    _ => lit_reg,
                };
                self.emit_call_with_args("aot_value_eq", &[cmp_target, lit_handle]);
                let eq_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(eq_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(eq_reg)),
                    rhs: MachineOperand::Immediate(0),
                });
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::NotEqual,
                    target: match_lbl.to_string(),
                });
                self.emit(MachineInstruction::Branch {
                    target: fail_lbl.to_string(),
                });
            }
            HirPattern::Or(p1, p2) => {
                let try_p2_lbl = self.fresh_label("match_or_p2");
                self.lower_pattern_check(target_reg, p1, match_lbl, &try_p2_lbl);

                let p2_id = self.func.create_block(&try_p2_lbl);
                self.current_block_id = p2_id;
                self.lower_pattern_check(target_reg, p2, match_lbl, fail_lbl);
            }
            HirPattern::EnumVariant(name, sub_pats) => {
                if sub_pats.len() > 1 {
                    self.unsupported(format!(
                        "enum variant pattern `{name}` has {} sub-patterns; only single-payload variants are supported in the native backend",
                        sub_pats.len()
                    ));
                    self.emit(MachineInstruction::Branch {
                        target: fail_lbl.to_string(),
                    });
                    return;
                }
                // Prefer packed-tag cells (`[tag i64][payload]`) when we know
                // the discriminant — keeps Phase 19 ELF freestanding of
                // `aot_enum_*` while NJIT still resolves those helpers.
                let resolved_tag = self
                    .match_scrutinee_enum
                    .as_deref()
                    .and_then(|en| {
                        let qualified = format!("{}::{}", clean_type_name(en), name);
                        self.variant_tags.get(&qualified).copied()
                    })
                    .or_else(|| self.variant_tags.get(name).copied());
                if let Some((tag, _)) = resolved_tag {
                    let tag_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(tag_reg)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(*target_reg),
                            offset: 0,
                            index: None,
                        },
                        size: 8,
                    });
                    self.emit(MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(tag_reg)),
                        rhs: MachineOperand::Immediate(tag),
                    });
                    let tag_match_lbl = if sub_pats.is_empty() {
                        match_lbl.to_string()
                    } else {
                        self.fresh_label("enum_tag_match")
                    };
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Equal,
                        target: tag_match_lbl.clone(),
                    });
                    self.emit(MachineInstruction::Branch {
                        target: fail_lbl.to_string(),
                    });
                    if !sub_pats.is_empty() {
                        let block_id = self.func.create_block(&tag_match_lbl);
                        self.current_block_id = block_id;
                        let payload_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(payload_reg)),
                            src: MachineOperand::Memory {
                                base: MachineRegister::Virtual(*target_reg),
                                offset: 8,
                                index: None,
                            },
                            size: 8,
                        });
                        self.lower_pattern_check(&payload_reg, &sub_pats[0], match_lbl, fail_lbl);
                    }
                    return;
                }
                // Object-shaped enums (no compile-time tag): compare `.tag`.
                let (_, variant_name) = Self::split_variant_key(name);
                let var_lit = self.lower_literal(&HirLiteral::String(variant_name));
                let var_handle = self.func.alloc_vreg();
                self.emit_call_with_args("aot_make_string", &[var_lit]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(var_handle)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit_call_with_args("aot_enum_tag_eq", &[*target_reg, var_handle]);
                let eq_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(eq_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(eq_reg)),
                    rhs: MachineOperand::Immediate(0),
                });

                let tag_match_lbl = if sub_pats.is_empty() {
                    match_lbl.to_string()
                } else {
                    self.fresh_label("enum_tag_match")
                };

                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::NotEqual,
                    target: tag_match_lbl.clone(),
                });
                self.emit(MachineInstruction::Branch {
                    target: fail_lbl.to_string(),
                });

                if !sub_pats.is_empty() {
                    let block_id = self.func.create_block(&tag_match_lbl);
                    self.current_block_id = block_id;
                    self.emit_call_with_args("aot_enum_payload", &[*target_reg]);
                    let payload_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(payload_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    self.lower_pattern_check(&payload_reg, &sub_pats[0], match_lbl, fail_lbl);
                }
            }
        }
    }

    pub fn bind_pattern_variables(&mut self, pattern: &HirPattern, val_reg: VirtualRegister) {
        match pattern {
            HirPattern::Variable(var_name) => {
                let slot = self.alloc_stack_slot(8);
                let off = -(slot + 8);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(off),
                    src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                });
                self.declare_local(var_name, off, None);
            }
            HirPattern::Or(p1, p2) => {
                self.bind_pattern_variables(p1, val_reg);
                self.bind_pattern_variables(p2, val_reg);
            }
            HirPattern::EnumVariant(name, sub_pats) => {
                if sub_pats.len() > 1 {
                    self.unsupported(format!(
                        "enum variant pattern `{name}` has {} sub-patterns; only single-payload variants are supported in the native backend",
                        sub_pats.len()
                    ));
                    return;
                }
                if !sub_pats.is_empty() {
                    let payload_reg = if self.match_scrutinee_enum.as_deref().is_some_and(|en| {
                        self.variant_tags.contains_key(&format!(
                            "{}::{}",
                            clean_type_name(en),
                            name
                        ))
                    }) || self.variant_tags.contains_key(name)
                    {
                        // Packed-tag cell: payload word at offset 8.
                        let r = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::Memory {
                                base: MachineRegister::Virtual(val_reg),
                                offset: 8,
                                index: None,
                            },
                            size: 8,
                        });
                        r
                    } else {
                        self.emit_call_with_args("aot_enum_payload", &[val_reg]);
                        let boxed = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        // Object-enum payloads are handles; unbox scalars.
                        self.emit_call_with_args("aot_unbox", &[boxed]);
                        let r = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        r
                    };
                    self.bind_pattern_variables(&sub_pats[0], payload_reg);
                }
            }
            _ => {}
        }
    }

    /// Build a packed-tag enum cell `[tag i64][payload]` using Phase-19 tracked
    /// allocation when possible. `key` is any variant_tags lookup key
    /// (`Direction::North`, `None`, …).
    pub fn emit_construct_enum(
        &mut self,
        key: &str,
        payload_reg: Option<VirtualRegister>,
    ) -> VirtualRegister {
        let non_esc = std::mem::take(&mut self.current_let_non_escaping);
        let (tag, _has_payload) = self.variant_tags.get(key).copied().unwrap_or_else(|| {
            // Unknown key: still emit a cell with tag 0 so lowering stays total.
            (0, payload_reg.is_some())
        });
        if tag < 0 {
            self.unsupported(format!("negative enum discriminant tag {tag}"));
        }
        // Spill payload before the alloc call. The payload is often the result
        // of a Call still live in a vreg that coalesces with RAX; the alloc
        // returns in RAX and would otherwise clobber it (`Opt::SomeVal(f(1))`).
        let payload_slot = payload_reg.map(|pay_reg| {
            let slot = self.alloc_stack_slot(8);
            let off = -(slot + 8);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(off),
                src: MachineOperand::Register(MachineRegister::Virtual(pay_reg)),
            });
            off
        });
        let size_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(size_reg)),
            src: MachineOperand::Immediate(16),
        });
        if self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            if non_esc {
                self.emit_tracked_alloc(size_reg);
            } else {
                self.emit_call_with_args("adesh_rt_alloc_enum", &[size_reg]);
            }
        } else {
            self.emit_call_with_args("aot_alloc", &[size_reg]);
        }
        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });

        let tag_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(tag_reg)),
            src: MachineOperand::Immediate(tag),
        });
        self.emit(MachineInstruction::Store {
            dst: MachineOperand::Memory {
                base: MachineRegister::Virtual(ptr_reg),
                offset: 0,
                index: None,
            },
            src: MachineOperand::Register(MachineRegister::Virtual(tag_reg)),
            size: 8,
        });

        if let Some(off) = payload_slot {
            let pay_reg = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(pay_reg)),
                src: MachineOperand::StackSlot(off),
            });
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Virtual(ptr_reg),
                    offset: 8,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(pay_reg)),
                size: 8,
            });
        } else {
            let zero_reg = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                src: MachineOperand::Immediate(0),
            });
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Virtual(ptr_reg),
                    offset: 8,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                size: 8,
            });
        }
        if self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            let (enum_name, variant_name) = Self::split_variant_key(key);
            let enum_reg = self.lower_literal(&HirLiteral::String(enum_name));
            let variant_reg = self.lower_literal(&HirLiteral::String(variant_name));
            self.emit_call_with_args("adesh_rt_register_enum", &[ptr_reg, enum_reg, variant_reg]);
            let result = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(result)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            return result;
        }
        ptr_reg
    }

    fn split_variant_key(key: &str) -> (String, String) {
        if let Some((e, v)) = key.split_once("::") {
            return (e.to_string(), v.to_string());
        }
        if let Some((e, v)) = key.split_once('.') {
            return (e.to_string(), v.to_string());
        }
        match key {
            "None" | "Some" => ("Option".to_string(), key.to_string()),
            "Ok" | "Err" => ("Result".to_string(), key.to_string()),
            _ => ("Enum".to_string(), key.to_string()),
        }
    }

    /// Pack enum constructor args the way the interpreter does: none → no
    /// payload, one → scalar, many → array.
    fn emit_enum_payload_handle(&mut self, args: &[HirExpr]) -> Option<VirtualRegister> {
        match args.len() {
            0 => None,
            1 => {
                // Packed-tag cells store scalar payloads as raw words so match
                // bindings stay freestanding (Load at +8, no `aot_unbox`). Only
                // known heap types go through `lower_to_handle`. Untyped Call
                // results (`Opt::SomeVal(f(1))`) must stay raw — wrapping them
                // with `aot_wrap_ptr` made match bindings read handle bits.
                let ty = self.infer_expr_type(&args[0]);
                let heap_payload = matches!(
                    ty,
                    Some(
                        HirType::String
                            | HirType::Array(_, _)
                            | HirType::Dict(_, _)
                            | HirType::Set(_)
                            | HirType::Object
                            | HirType::Class(_)
                            | HirType::Instance(_)
                            | HirType::Shared(_)
                            | HirType::Weak(_)
                            | HirType::Tuple(_)
                            | HirType::Function(_, _)
                            | HirType::Promise(_)
                    )
                );
                // A match binding has no static type, so the bare word of
                // these would read as an integer.
                let needs_type = self
                    .target
                    .arch_descriptor()
                    .runtime_capabilities
                    .allocation
                    && (is_float_type(ty.as_ref())
                        || matches!(ty, Some(HirType::Bool | HirType::Char)));
                if heap_payload || needs_type {
                    Some(self.lower_to_handle(&args[0]))
                } else {
                    Some(self.lower_expression(&args[0]))
                }
            }
            _ => {
                let handles: Vec<_> = args.iter().map(|a| self.lower_to_handle(a)).collect();
                let count = handles.len() as i32;
                let size = count * 8;
                let slot = self.alloc_stack_slot(size);
                let base_off = -(slot + size);
                let fp_reg = self.frame_pointer_reg();
                for (i, h) in handles.iter().enumerate() {
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: base_off + (i as i32 * 8),
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                        size: 8,
                    });
                }
                let ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                });
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Immediate((slot + size) as i64),
                });
                let count_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                    src: MachineOperand::Immediate(count as i64),
                });
                self.emit_call_with_args("aot_make_plain_array", &[ptr_reg, count_reg]);
                let out = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                Some(out)
            }
        }
    }

    /// Emit `aot_std_call(method, args[], n)` for the interpreter `std.*` bit
    /// intrinsics namespace.
    fn emit_std_intrinsic_call(&mut self, method_name: &str, args: &[HirExpr]) -> VirtualRegister {
        let str_reg = self.lower_literal(&HirLiteral::String(method_name.to_string()));
        let method_handle = self.func.alloc_vreg();
        self.emit_call_with_args("aot_make_string", &[str_reg]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(method_handle)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        let handles: Vec<_> = args.iter().map(|a| self.lower_to_handle(a)).collect();
        let count = handles.len() as i32;
        let size = count.max(1) * 8;
        let slot = self.alloc_stack_slot(size);
        let base_off = -(slot + size);
        let fp_reg = self.frame_pointer_reg();
        for (i, h) in handles.iter().enumerate() {
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Physical(fp_reg),
                    offset: base_off + (i as i32 * 8),
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                size: 8,
            });
        }
        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Immediate((slot + size) as i64),
        });
        let count_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
            src: MachineOperand::Immediate(count as i64),
        });
        self.emit_call_with_args("aot_std_call", &[method_handle, ptr_reg, count_reg]);
        let boxed = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        // Unbox to a raw word (Bool → 0/1). Callers that need `true`/`false`
        // text rely on `infer_expr_type` marking `std.bit_test` as Bool so
        // print uses `aot_print_bool`.
        self.emit_call_with_args("aot_unbox", &[boxed]);
        let raw = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(raw)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        raw
    }

    /// Dispatch a free function used by inlined `.adesh` stdlibs (`io_stdout_write`,
    /// `path_sep`, …). Prefer a direct C ABI call into `libadesh_runtime` when the
    /// symbol is exported there; `aot_stdlib_builtin_call` is JIT-only and does not
    /// exist in the freestanding/AOT runtime archive.
    fn emit_stdlib_builtin_call(&mut self, fn_name: &str, args: &[HirExpr]) -> VirtualRegister {
        // Phase 28 / memory-engineering: `fileOpen` / `fileRelease` are exported
        // from `libadesh_runtime` (`sys_io.rs`) and must not go through the
        // JIT-only `aot_stdlib_builtin_call` trampoline.
        if fn_name == "fileOpen" || fn_name == "File.open" {
            let path = args
                .first()
                .map(|a| self.lower_to_handle(a))
                .unwrap_or_else(|| {
                    let z = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(z)),
                        src: MachineOperand::Immediate(0),
                    });
                    z
                });
            let flags = if let Some(a) = args.get(1) {
                self.lower_to_handle(a)
            } else {
                let z = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(z)),
                    src: MachineOperand::Immediate(0),
                });
                z
            };
            let mode = if let Some(a) = args.get(2) {
                self.lower_to_handle(a)
            } else {
                let z = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(z)),
                    src: MachineOperand::Immediate(0o644),
                });
                z
            };
            self.emit_call_with_args("fileOpen", &[path, flags, mode]);
            let out = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            return out;
        }
        if fn_name == "fileRelease" || fn_name == "File.release" {
            let fd = args
                .first()
                .map(|a| self.lower_to_handle(a))
                .unwrap_or_else(|| {
                    let z = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(z)),
                        src: MachineOperand::Immediate(0),
                    });
                    z
                });
            self.emit_call_with_args("fileRelease", &[fd]);
            let out = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            return out;
        }

        let handles: Vec<_> = args.iter().map(|a| self.lower_to_handle(a)).collect();
        // Runtime-exported stream/path/env helpers share the function name.
        if matches!(
            fn_name,
            "io_stdout_write"
                | "io_stderr_write"
                | "io_stdin_readline"
                | "io_stdin_readchar"
                | "io_pack_number"
                | "io_unpack_number"
                | "path_sep"
                | "envGet"
                | "envSet"
                | "envUnset"
                | "envKeys"
                | "args"
                | "argc"
        ) {
            self.emit_call_with_args(fn_name, &handles);
            let out = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            return out;
        }

        let str_reg = self.lower_literal(&HirLiteral::String(fn_name.to_string()));
        let name_handle = self.func.alloc_vreg();
        self.emit_call_with_args("aot_make_string", &[str_reg]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(name_handle)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        let count = handles.len() as i32;
        let size = count.max(1) * 8;
        let slot = self.alloc_stack_slot(size);
        let base_off = -(slot + size);
        let fp_reg = self.frame_pointer_reg();
        for (i, h) in handles.iter().enumerate() {
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Physical(fp_reg),
                    offset: base_off + (i as i32 * 8),
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                size: 8,
            });
        }
        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Immediate((slot + size) as i64),
        });
        let count_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
            src: MachineOperand::Immediate(count as i64),
        });
        self.emit_call_with_args(
            "aot_stdlib_builtin_call",
            &[name_handle, ptr_reg, count_reg],
        );
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        out
    }

    pub fn fresh_label(&mut self, prefix: &str) -> String {
        self.label_counter += 1;
        format!("{}_{}", prefix, self.label_counter)
    }

    fn is_avr(&self) -> bool {
        self.target.architecture == Architecture::Embedded(EmbeddedArchitecture::Avr)
    }

    fn is_dsp56000(&self) -> bool {
        self.target.architecture == Architecture::Dsp56000
    }

    fn has_legalized_32bit(&self) -> bool {
        self.is_avr() || self.is_dsp56000() || self.target.architecture == Architecture::I8086
    }

    fn is_word32_target(&self) -> bool {
        self.target.arch_descriptor().register_width_bits == 32
    }

    /// On 32-bit targets, runtime helpers that take `i64` parameters receive only the low word
    /// from 32-bit callers, so signed values must use the `i32` entry points.
    fn signed_boxing_fn(&self, default: &'static str) -> &'static str {
        if self.is_word32_target() {
            "aot_make_i32"
        } else {
            default
        }
    }

    /// Widen a native scalar vreg to a 32-bit (`width == 4`) vreg on AVR/DSP56000 when the
    /// destination expects `i32`/`u32` (sign-extending signed types and zero-extending unsigned types).
    fn widen_to_32_if_needed(
        &mut self,
        vreg: VirtualRegister,
        src_ty: Option<&HirType>,
        dst_ty: Option<&HirType>,
    ) -> VirtualRegister {
        if !self.has_legalized_32bit()
            || !matches!(dst_ty, Some(HirType::I32 | HirType::U32))
            || self.func.vreg_width(vreg, 2) == 4
        {
            return vreg;
        }
        let wide = self.func.alloc_vreg();
        self.func.set_vreg_width(wide, 4);
        if matches!(
            src_ty,
            Some(HirType::U8 | HirType::U16 | HirType::Bool | HirType::Char)
        ) {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(wide)),
                src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
            });
        } else {
            let sign = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(sign)),
                src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
            });
            let sign_shift = if self.is_dsp56000() { 23 } else { 15 };
            self.emit(MachineInstruction::Sar {
                dst: MachineOperand::Register(MachineRegister::Virtual(sign)),
                src: MachineOperand::Immediate(sign_shift),
            });
            self.emit(MachineInstruction::Custom {
                name: "pack_i32".to_string(),
                operands: vec![
                    MachineOperand::Register(MachineRegister::Virtual(wide)),
                    MachineOperand::Register(MachineRegister::Virtual(vreg)),
                    MachineOperand::Register(MachineRegister::Virtual(sign)),
                ],
            });
        }
        wide
    }

    /// Register to adjust for outgoing stack arguments.
    fn stack_pointer_reg(&self) -> PhysicalRegister {
        match self.target.architecture {
            Architecture::AArch64 => PhysicalRegister(31), // SP
            Architecture::RiscV64 => PhysicalRegister(2),  // SP (x2)
            Architecture::Embedded(EmbeddedArchitecture::Avr) => PhysicalRegister(32), // PSEUDO_SP
            Architecture::Dsp56000 => PhysicalRegister(15), // R7 (SW stack pointer)
            _ => PhysicalRegister(4),                      // RSP / ESP / SP
        }
    }

    /// An unannotated global initialised from a plain integer literal that
    /// fits the natural word of a 32-bit target keeps the natural `Int` type
    /// instead of inferring a genuine 64-bit integer.
    fn natural_global_type(
        &self,
        inferred: Option<HirType>,
        init: Option<&HirExpr>,
    ) -> Option<HirType> {
        if self.target.architecture == Architecture::X86
            && matches!(inferred, Some(HirType::I64 | HirType::Int))
            && matches!(init, Some(HirExpr::Literal(HirLiteral::Int(n))) if i32::try_from(*n).is_ok())
        {
            return Some(HirType::Int);
        }
        inferred
    }

    fn scalar_slot_size(&self) -> i32 {
        match self.target.architecture {
            Architecture::Dsp56000 => 1,
            Architecture::I8086 | Architecture::Embedded(EmbeddedArchitecture::Avr) => 2,
            Architecture::X86 => 4,
            _ => 8,
        }
    }

    fn abi_type(&self, ty: Option<&HirType>) -> AbiType {
        if (self.target.architecture == Architecture::I8086 || self.is_avr() || self.is_dsp56000())
            && matches!(ty, Some(HirType::Int))
        {
            AbiType::i16()
        } else if self.target.architecture == Architecture::X86 && matches!(ty, Some(HirType::Int))
        {
            AbiType::i32()
        } else {
            hir_type_to_abi_type(ty)
        }
    }

    fn local_slot_size(&self, ty: Option<&HirType>) -> i32 {
        match self.target.architecture {
            Architecture::Dsp56000 => match ty {
                Some(HirType::I32 | HirType::U32 | HirType::F32) => 2,
                Some(HirType::I64 | HirType::U64 | HirType::Float | HirType::F64) => 4,
                _ => 1,
            },
            Architecture::I8086 | Architecture::Embedded(EmbeddedArchitecture::Avr) => match ty {
                Some(HirType::I32 | HirType::U32 | HirType::F32) => 4,
                Some(HirType::I64 | HirType::U64 | HirType::Float | HirType::F64) => 8,
                _ => 2,
            },
            Architecture::X86 => match ty {
                Some(HirType::I64 | HirType::U64 | HirType::Float | HirType::F64) => 8,
                _ => 4,
            },
            _ => 8,
        }
    }

    fn is_wide_integer_type(ty: Option<&HirType>) -> bool {
        matches!(
            ty,
            Some(HirType::I64 | HirType::U64 | HirType::I128 | HirType::U128)
        )
    }

    fn is_overwide_for_i8086(ty: Option<&HirType>) -> bool {
        matches!(
            ty,
            Some(HirType::I64 | HirType::U64 | HirType::I128 | HirType::U128)
        )
    }

    fn normalize_target_int_type(&self, expr: &HirExpr, ty: Option<HirType>) -> Option<HirType> {
        if self.has_legalized_32bit() {
            let fits_native_signed = |v: i64| {
                if self.is_dsp56000() {
                    (-(1 << 23)..(1 << 23)).contains(&v)
                } else {
                    i16::try_from(v).is_ok()
                }
            };
            let fits_native_unsigned = |v: i64| {
                if self.is_dsp56000() {
                    (0..(1 << 24)).contains(&v)
                } else {
                    u16::try_from(v).is_ok()
                }
            };
            return match expr {
                HirExpr::Literal(HirLiteral::Int(value)) if fits_native_signed(*value) => {
                    Some(HirType::I16)
                }
                HirExpr::Literal(HirLiteral::Int(value)) if fits_native_unsigned(*value) => {
                    Some(HirType::U16)
                }
                HirExpr::Literal(HirLiteral::Int(value)) if i32::try_from(*value).is_ok() => {
                    Some(HirType::I32)
                }
                HirExpr::Literal(HirLiteral::Int(value)) if u32::try_from(*value).is_ok() => {
                    Some(HirType::U32)
                }
                HirExpr::Literal(
                    HirLiteral::I64(_) | HirLiteral::U64(_) | HirLiteral::BigInt(_),
                ) => ty,
                HirExpr::Cast(_, cast_ty) => Some(cast_ty.clone()),
                HirExpr::BinaryOp(lhs, _, rhs) => {
                    let l_norm = self.normalize_target_int_type(lhs, self.infer_expr_type(lhs));
                    let r_norm = self.normalize_target_int_type(rhs, self.infer_expr_type(rhs));
                    if Self::is_wide_integer_type(l_norm.as_ref())
                        || Self::is_wide_integer_type(r_norm.as_ref())
                    {
                        ty
                    } else if matches!(l_norm, Some(HirType::I32))
                        || matches!(r_norm, Some(HirType::I32))
                    {
                        if matches!(ty, Some(HirType::Bool)) {
                            ty
                        } else {
                            Some(HirType::I32)
                        }
                    } else if matches!(l_norm, Some(HirType::U32))
                        || matches!(r_norm, Some(HirType::U32))
                    {
                        if matches!(ty, Some(HirType::Bool)) {
                            ty
                        } else {
                            Some(HirType::U32)
                        }
                    } else if matches!(ty, Some(HirType::I64 | HirType::Int)) {
                        Some(HirType::I16)
                    } else {
                        ty
                    }
                }
                HirExpr::UnaryOp(_, inner) => {
                    let i_norm = self.normalize_target_int_type(inner, self.infer_expr_type(inner));
                    if Self::is_wide_integer_type(i_norm.as_ref()) {
                        ty
                    } else if matches!(i_norm, Some(HirType::I32 | HirType::U32)) {
                        if matches!(ty, Some(HirType::Bool)) {
                            ty
                        } else {
                            i_norm
                        }
                    } else if matches!(ty, Some(HirType::I64 | HirType::Int)) {
                        Some(HirType::I16)
                    } else {
                        ty
                    }
                }
                _ => ty,
            };
        }
        if self.target.architecture != Architecture::X86 {
            return ty;
        }
        match expr {
            HirExpr::Literal(HirLiteral::Int(value)) if i32::try_from(*value).is_ok() => {
                Some(HirType::I32)
            }
            HirExpr::Literal(HirLiteral::Int(value)) if u32::try_from(*value).is_ok() => {
                Some(HirType::U32)
            }
            HirExpr::Literal(HirLiteral::I64(_) | HirLiteral::U64(_) | HirLiteral::BigInt(_)) => ty,
            HirExpr::Cast(_, cast_ty) => Some(cast_ty.clone()),
            HirExpr::BinaryOp(lhs, _, rhs) => {
                let lhs_wide = self
                    .normalize_target_int_type(lhs, self.infer_expr_type(lhs))
                    .is_some_and(|ty| matches!(ty, HirType::I64 | HirType::U64));
                let rhs_wide = self
                    .normalize_target_int_type(rhs, self.infer_expr_type(rhs))
                    .is_some_and(|ty| matches!(ty, HirType::I64 | HirType::U64));
                if lhs_wide || rhs_wide {
                    ty
                } else if matches!(ty, Some(HirType::I64)) {
                    Some(HirType::I32)
                } else {
                    ty
                }
            }
            HirExpr::UnaryOp(_, inner) => {
                let inner_wide = self
                    .normalize_target_int_type(inner, self.infer_expr_type(inner))
                    .is_some_and(|ty| matches!(ty, HirType::I64 | HirType::U64));
                if inner_wide {
                    ty
                } else if matches!(ty, Some(HirType::I64)) {
                    Some(HirType::I32)
                } else {
                    ty
                }
            }
            _ => ty,
        }
    }

    /// Register representing the frame pointer base for local stack slots.
    fn frame_pointer_reg(&self) -> PhysicalRegister {
        match self.target.architecture {
            Architecture::AArch64 => PhysicalRegister(29), // X29 (FP)
            Architecture::RiscV64 => PhysicalRegister(8),  // S0 / FP (x8)
            Architecture::Embedded(EmbeddedArchitecture::Avr) => PhysicalRegister(28), // Y (r29:r28)
            Architecture::Dsp56000 => PhysicalRegister(14),                            // R6 (FP)
            _ => PhysicalRegister(5), // RBP / EBP / BP
        }
    }

    /// Primary integer return register for the target calling convention.
    pub(super) fn return_reg(&self) -> PhysicalRegister {
        self.call_conv
            .return_registers()
            .first()
            .copied()
            .unwrap_or(PhysicalRegister(0))
    }

    /// Scratch register used as the hidden closure environment (static chain) pointer.
    /// Must NOT collide with any argument register or codegen scratch register:
    /// - x86-64: R10 (`PhysicalRegister(10)`)
    /// - AArch64: X10 (`PhysicalRegister(10)`)
    /// - RISC-V: t3 (`PhysicalRegister(28)`, since `PhysicalRegister(10)` is `a0`!)
    fn closure_env_reg(&self) -> PhysicalRegister {
        match self.target.architecture {
            Architecture::RiscV64 => PhysicalRegister(28), // t3
            Architecture::X86 | Architecture::I8086 => PhysicalRegister(1), // ECX / CX
            Architecture::Embedded(EmbeddedArchitecture::Avr) => PhysicalRegister(18),
            Architecture::Dsp56000 => PhysicalRegister(11), // R5
            _ => PhysicalRegister(10),                      // R10 / X10
        }
    }

    /// Raise the exception value in `handle` and end the current block.
    ///
    /// `rethrow` marks an exception raised while another is being handled.
    pub(super) fn emit_throw(&mut self, handle: VirtualRegister, rethrow: bool) {
        // Coroutine poll is an `extern "C"` entry. A native unwind out of
        // that frame aborts, so async throws stay on the cooperative path
        // and the awaiter observes `POLL_PANICKED`.
        if self.uses_native_unwind() && self.coro_frame_slot.is_none() {
            let sym = if rethrow {
                "adesh_rt_unwind_rethrow"
            } else {
                "adesh_rt_unwind_throw"
            };
            self.emit_call_with_args(sym, &[handle]);
            self.emit(MachineInstruction::Return);
        } else {
            self.emit_call_with_args("aot_throw_exception", &[handle]);
            self.emit_leave_with_pending_exception();
        }
    }

    /// Cooperative unwinding: leave the current statement with the pending
    /// exception still set, for the enclosing `catch` or for the caller.
    fn emit_leave_with_pending_exception(&mut self) {
        // Emit pending defers without draining the compile-time stack: sibling
        // CFG arms (e.g. `if flag { throw }` fallthrough) still need those
        // entries for normal-return epilogues. Exactly-once comes from skipping
        // Block/If defer epilogues when `block_is_terminated()` after this.
        // Likewise `try_stack` is popped so the defers cannot re-enter here.
        if let Some(try_ctx) = self.try_stack.pop() {
            self.emit_defers_since(try_ctx.defer_mark);
            self.abandon_tracked_scopes_down_to(try_ctx.tracked_mark);
            self.emit(MachineInstruction::Branch {
                target: try_ctx.catch_coop_label.clone(),
            });
            self.try_stack.push(try_ctx);
        } else {
            self.emit_defers_since(0);
            if self.coro_frame_slot.is_some() {
                self.emit_coro_panic_exit();
            } else {
                self.emit_exit_scopes_down_to_non_destructive(0, None);
                if self.func.name == "main" {
                    self.emit_uncaught_exception_exit();
                }
                self.emit(MachineInstruction::Return);
            }
        }
    }

    /// Whether evaluating `expr` itself (not its operands) runs code that can
    /// leave an exception pending.
    fn call_may_throw(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name) => {
                    let is_value = self.local_vars.contains_key(name)
                        || self.captured_vars.contains_key(name)
                        || self.param_names.contains(name);
                    is_value
                        || (self.fn_signatures.contains_key(name)
                            && !self.scope.non_throwing_functions.contains(name))
                }
                _ => true,
            },
            HirExpr::MethodCall(..) | HirExpr::NewInstance(..) => true,
            _ => false,
        }
    }

    /// After a call that may have thrown: on targets without native unwinding
    /// the callee returns normally with the exception pending, so stop here
    /// instead of running on with a meaningless result.
    fn emit_callee_exception_check(&mut self) {
        if self.uses_native_unwind()
            || self.emitting_defers > 0
            || self.block_is_terminated()
            || !self
                .target
                .arch_descriptor()
                .runtime_capabilities
                .exceptions
        {
            return;
        }
        let ok_lbl = self.fresh_label("call_ok");
        let threw_lbl = self.fresh_label("call_threw");
        self.emit_call_with_args("aot_has_exception", &[]);
        let ret_reg = self.return_reg();
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: threw_lbl.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: ok_lbl.clone(),
        });
        self.current_block_id = self.func.create_block(&threw_lbl);
        self.emit_leave_with_pending_exception();
        self.current_block_id = self.func.create_block(&ok_lbl);
    }

    /// Raise the error an index helper reported.
    ///
    /// Call directly after the helper, while its result is still in the return
    /// register; the result is there again afterwards.
    pub(super) fn emit_index_error_check(&mut self) {
        if !self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .exceptions
        {
            // The helper call itself was already rejected as unsupported.
            return;
        }
        let ret_reg = self.return_reg();
        let suspect_lbl = self.fresh_label("index_suspect");
        let raise_lbl = self.fresh_label("index_raise");
        let ok_lbl = self.fresh_label("index_ok");
        let result = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(result)),
            src: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
        });
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(result)),
            rhs: MachineOperand::Immediate(adesh_runtime::INDEX_ERROR_WORD as i64),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: suspect_lbl.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: ok_lbl.clone(),
        });

        // An element can hold the same word: only a pending exception decides.
        self.current_block_id = self.func.create_block(&suspect_lbl);
        self.emit_call_with_args("aot_has_exception", &[]);
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: raise_lbl.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: ok_lbl.clone(),
        });

        self.current_block_id = self.func.create_block(&raise_lbl);
        self.emit_call_with_args("aot_get_exception", &[]);
        let error = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(error)),
            src: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
        });
        self.emit_throw(error, false);

        self.current_block_id = self.func.create_block(&ok_lbl);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(result)),
        });
    }

    /// Bounds check for an array that lives in this stack frame. Returns the
    /// index to use, with negative reads resolved from the end. Other raw
    /// pointers have no known length and are returned unchanged.
    fn emit_stack_array_check(
        &mut self,
        target: &HirExpr,
        index: VirtualRegister,
        is_write: bool,
    ) -> VirtualRegister {
        let HirExpr::LoadVar(name) = target else {
            return index;
        };
        let Some(&len) = self.unboxed_raw_arrays.get(name) else {
            return index;
        };
        let reg = |v| MachineOperand::Register(MachineRegister::Virtual(v));
        let position = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(position),
            src: reg(index),
        });
        if !is_write {
            // position < 0 ? position + len : position
            let sign = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: reg(sign),
                src: reg(index),
            });
            self.emit(MachineInstruction::Sar {
                dst: reg(sign),
                src: MachineOperand::Immediate(self.scalar_slot_size() as i64 * 8 - 1),
            });
            self.emit(MachineInstruction::And {
                dst: reg(sign),
                src: MachineOperand::Immediate(len as i64),
            });
            self.emit(MachineInstruction::Add {
                dst: reg(position),
                src: reg(sign),
            });
        }
        let bad_lbl = self.fresh_label("bounds_fail");
        let ok_lbl = self.fresh_label("bounds_ok");
        self.emit(MachineInstruction::Compare {
            lhs: reg(position),
            rhs: MachineOperand::Immediate(len as i64),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::AboveOrEqual,
            target: bad_lbl.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: ok_lbl.clone(),
        });
        self.current_block_id = self.func.create_block(&bad_lbl);
        let message = |text: &str| HirExpr::Literal(HirLiteral::String(text.to_string()));
        if self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .exceptions
        {
            if is_write {
                let negative_lbl = self.fresh_label("bounds_negative");
                let high_lbl = self.fresh_label("bounds_high");
                self.emit(MachineInstruction::Compare {
                    lhs: reg(position),
                    rhs: MachineOperand::Immediate(0),
                });
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::LessThan,
                    target: negative_lbl.clone(),
                });
                self.emit(MachineInstruction::Branch {
                    target: high_lbl.clone(),
                });
                self.current_block_id = self.func.create_block(&negative_lbl);
                let error = self.lower_to_handle(&message(adesh_runtime::ERR_NEGATIVE_INDEX_WRITE));
                self.emit_throw(error, false);
                self.current_block_id = self.func.create_block(&high_lbl);
            }
            let error = self.lower_to_handle(&message(adesh_runtime::ERR_INDEX_OUT_OF_BOUNDS));
            self.emit_throw(error, false);
        } else {
            self.emit_abort_with_msg(adesh_runtime::ERR_INDEX_OUT_OF_BOUNDS);
            self.emit(MachineInstruction::Return);
        }
        self.current_block_id = self.func.create_block(&ok_lbl);
        position
    }

    /// When inside a `try` block, emit a runtime exception check (`aot_has_exception`)
    /// that unwinds defers/tracked scopes and jumps straight to the active catch block
    /// so statements following a throwing call are not executed.
    fn emit_try_exception_check(&mut self) {
        if self.emitting_defers > 0 {
            return;
        }
        let Some(try_ctx) = self.try_stack.last().cloned() else {
            return;
        };
        let ok_lbl = self.fresh_label("try_ok");
        let unwind_lbl = self.fresh_label("try_unwind");
        let ret_reg = self.return_reg();

        self.emit_call_with_args("aot_has_exception", &[]);
        let flag_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
        });
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: ok_lbl.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: unwind_lbl.clone(),
        });

        let unwind_id = self.func.create_block(&unwind_lbl);
        self.current_block_id = unwind_id;
        // Temporarily pop try_stack while emitting unwind defers so defer statements
        // don't recursively trigger another try_exception_check back to this catch.
        let saved_try = self.try_stack.pop();
        self.emit_defers_since(try_ctx.defer_mark);
        self.abandon_tracked_scopes_down_to(try_ctx.tracked_mark);
        if let Some(t) = saved_try {
            self.try_stack.push(t);
        }
        self.emit(MachineInstruction::Branch {
            target: try_ctx.catch_coop_label,
        });

        let ok_id = self.func.create_block(&ok_lbl);
        self.current_block_id = ok_id;
    }

    /// Primary floating-point return register for the target calling convention.
    fn fp_return_reg(&self) -> PhysicalRegister {
        self.call_conv
            .fp_return_registers()
            .first()
            .copied()
            .unwrap_or_else(|| PhysicalRegister::xmm(0))
    }

    pub fn alloc_stack_slot(&mut self, size: i32) -> i32 {
        let slot = self.current_stack_offset;
        self.current_stack_offset += size;
        let alignment = self.scalar_slot_size();
        if self.current_stack_offset % alignment != 0 {
            self.current_stack_offset += alignment - (self.current_stack_offset % alignment);
        }
        self.func.stack_size = self.current_stack_offset as u64;
        slot
    }

    /// Emit a C-ABI call sequence using the production-grade ParallelMoveResolver:
    /// parallel argument shuffling for register parameters (GPR and Float/XMM) and stack parameters,
    /// shadow space management, and 16-byte stack alignment.
    pub fn emit_call_with_args(&mut self, symbol: &str, args: &[VirtualRegister]) {
        let typed_args: Vec<(VirtualRegister, RegisterClass)> =
            args.iter().map(|&v| (v, self.func.vreg_class(v))).collect();
        self.emit_call_with_typed_args_and_pops(symbol, &typed_args, 0);
    }

    pub fn emit_call_with_args_and_pops(
        &mut self,
        symbol: &str,
        args: &[VirtualRegister],
        callee_pops_bytes: i32,
    ) {
        let typed_args: Vec<(VirtualRegister, RegisterClass)> =
            args.iter().map(|&v| (v, self.func.vreg_class(v))).collect();
        self.emit_call_with_typed_args_and_pops(symbol, &typed_args, callee_pops_bytes);
    }

    /// True when a foreign-declared parameter is a C pointer / cstring slot.
    fn foreign_param_is_pointer(ty: &HirType) -> bool {
        matches!(
            ty,
            HirType::String
                | HirType::Borrow(_, _)
                | HirType::BorrowImmut(_)
                | HirType::BorrowMut(_)
        )
    }

    /// Marshal one argument for an `extern` callee under the C ABI.
    fn lower_foreign_arg(&mut self, arg: &HirExpr, param_ty: &HirType) -> VirtualRegister {
        if Self::foreign_param_is_pointer(param_ty) {
            match arg {
                HirExpr::Literal(HirLiteral::Null) => {
                    let reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    return reg;
                }
                HirExpr::Literal(HirLiteral::String(s)) => {
                    let str_idx = self.module.add_string(s);
                    let str_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                        src: MachineOperand::Symbol(format!("__str_{str_idx}")),
                    });
                    return str_reg;
                }
                _ => {
                    // Runtime string / handle → NUL-terminated C buffer.
                    let handle = self.lower_to_handle(arg);
                    self.emit_call_with_args("aot_value_to_string_cstr", &[handle]);
                    let out = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
                    });
                    return out;
                }
            }
        }
        self.lower_expression(arg)
    }

    /// Marshal a trailing variadic (`...`) argument by inferred C shape.
    fn lower_foreign_variadic_arg(&mut self, arg: &HirExpr) -> VirtualRegister {
        match self.infer_expr_type(arg) {
            Some(HirType::String) | Some(HirType::Borrow(_, _)) => {
                self.lower_foreign_arg(arg, &HirType::String)
            }
            Some(HirType::Null) => self.lower_foreign_arg(arg, &HirType::String),
            _ => match arg {
                HirExpr::Literal(HirLiteral::Null) => self.lower_foreign_arg(arg, &HirType::String),
                HirExpr::Literal(HirLiteral::String(_)) => {
                    self.lower_foreign_arg(arg, &HirType::String)
                }
                _ => self.lower_expression(arg),
            },
        }
    }

    /// Pack already-lowered element handles into a runtime array, optionally
    /// flattening spread elements (parallel `spread_flags`). Returns the
    /// array handle vreg (result in RAX). Used by array literals and rest
    /// argument packing at call sites.
    fn pack_handles_into_array(
        &mut self,
        handles: &[VirtualRegister],
        spread_flags: &[bool],
    ) -> VirtualRegister {
        let count = handles.len() as i32;
        let size = count.max(1) * 8;
        let slot = self.alloc_stack_slot(size);
        let base_off = -(slot + size);
        let fp_reg = self.frame_pointer_reg();

        for (i, h) in handles.iter().enumerate() {
            let off = base_off + (i as i32 * 8);
            self.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Physical(fp_reg),
                    offset: off,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                size: 8,
            });
        }

        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Immediate((slot + size) as i64),
        });

        let count_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
            src: MachineOperand::Immediate(count as i64),
        });

        let has_spread = spread_flags.iter().any(|&f| f);
        let out_reg = self.func.alloc_vreg();
        if has_spread {
            // Spread present: pass a parallel flags buffer and let the
            // runtime helper flatten spread elements into the result.
            let flags_size = size;
            let flags_slot = self.alloc_stack_slot(flags_size);
            let flags_base_off = -(flags_slot + flags_size);
            for (i, &is_spread) in spread_flags.iter().enumerate() {
                let flag_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
                    src: MachineOperand::Immediate(if is_spread { 1 } else { 0 }),
                });
                let off = flags_base_off + (i as i32 * 8);
                self.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Physical(fp_reg),
                        offset: off,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
                    size: 8,
                });
            }
            let flags_reg = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(flags_reg)),
                src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
            });
            self.emit(MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Virtual(flags_reg)),
                src: MachineOperand::Immediate((flags_slot + flags_size) as i64),
            });
            self.emit_call_with_args("aot_make_array_spread", &[ptr_reg, flags_reg, count_reg]);
        } else {
            self.emit_call_with_args("aot_make_array", &[ptr_reg, count_reg]);
        }

        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        self.func.mark_noalias(out_reg);
        out_reg
    }

    /// Build a 1-element heap cell holding `payload_handle`.
    fn emit_make_cell(&mut self, payload_handle: VirtualRegister) -> VirtualRegister {
        self.pack_handles_into_array(&[payload_handle], &[false])
    }

    /// Boxed i64 handle for index 0 (used with `aot_get_index` / `aot_set_index`).
    fn emit_index_zero_handle(&mut self) -> VirtualRegister {
        let zero = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(zero)),
            src: MachineOperand::Immediate(0),
        });
        let handle = self.func.alloc_vreg();
        self.emit_call_with_args(self.signed_boxing_fn("aot_make_i64"), &[zero]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(handle)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        handle
    }

    /// Load the cell handle for a boxed local or captured var.
    fn emit_load_boxed_cell(&mut self, name: &str) -> VirtualRegister {
        let cell = self.func.alloc_vreg();
        if let Some((slot, _)) = self.local_vars.get(name).cloned() {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(cell)),
                src: MachineOperand::StackSlot(slot),
            });
        } else if let Some(&env_off) = self.captured_vars.get(name) {
            let env_ptr_reg = self.func.alloc_vreg();
            let env_slot = self.closure_env_slot.expect("closure_env_slot must be set");
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(env_ptr_reg)),
                src: MachineOperand::StackSlot(env_slot),
            });
            let word_bytes = self.scalar_slot_size() as u8;
            self.emit(MachineInstruction::Load {
                dst: MachineOperand::Register(MachineRegister::Virtual(cell)),
                src: MachineOperand::Memory {
                    base: MachineRegister::Virtual(env_ptr_reg),
                    offset: env_off,
                    index: None,
                },
                size: word_bytes,
            });
        } else {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(cell)),
                src: MachineOperand::Immediate(0),
            });
        }
        cell
    }

    /// Read payload from a heap cell and unbox scalars to raw words.
    fn emit_unbox_cell_payload(&mut self, cell: VirtualRegister) -> VirtualRegister {
        let zero = self.emit_index_zero_handle();
        let elem = self.func.alloc_vreg();
        self.emit_call_with_args("aot_get_index", &[cell, zero]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(elem)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        self.emit_call_with_args("aot_unbox", &[elem]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(elem)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        elem
    }

    /// Write `payload_handle` into a heap cell at index 0 (in place).
    fn emit_store_cell_payload(&mut self, cell: VirtualRegister, payload_handle: VirtualRegister) {
        let zero = self.emit_index_zero_handle();
        self.emit_call_with_args("aot_set_index", &[cell, zero, payload_handle]);
    }

    pub fn emit_call_with_typed_args(
        &mut self,
        symbol: &str,
        args: &[(VirtualRegister, RegisterClass)],
    ) {
        self.emit_call_with_typed_args_and_pops(symbol, args, 0);
    }

    fn check_runtime_capability_for_call(&mut self, symbol: &str) -> bool {
        let desc = self.target.arch_descriptor();
        if desc.runtime_profile == RuntimeProfile::FullNative
            && desc.runtime_capabilities.allocation
        {
            return true;
        }
        if symbol.starts_with("adesh_std_") {
            self.unsupported(format!(
                "standard library symbol `{symbol}` requires FullNative runtime on target `{}` ({:?})",
                self.target.triple_string(),
                desc.runtime_profile
            ));
            return false;
        }
        if !symbol.starts_with("aot_") && !symbol.starts_with("adesh_rt_") {
            return true;
        }
        let caps = desc.runtime_capabilities;
        let is_i686 = self.target.architecture == Architecture::X86;
        let required: (&str, bool) = match symbol {
            "aot_print_newline"
            | "aot_print_space"
            | "aot_print_cstr"
            | "aot_print_bool"
            | "aot_print_i64"
            | "aot_print_u64"
            | "aot_print_i32_narrow"
            | "aot_print_f64_narrow"
            | "aot_abort_str"
            | "aot_panic_at" => ("printing", caps.printing),
            "aot_print_i16" | "aot_print_u16" | "aot_print_i32" | "aot_print_u32" => {
                ("printing", caps.printing && !is_i686)
            }
            "aot_print_string" | "aot_print_char" | "aot_print_null" => {
                ("allocation / dynamic runtime", caps.allocation)
            }
            "aot_print_f32" | "aot_print_f64" | "aot_math_f64" => ("floating-point runtime", false),
            "adesh_rt_free_tracked"
            | "adesh_rt_arc_drop"
            | "adesh_rt_weak_drop"
            | "aot_release_handle"
            | "aot_finish_class_object"
            | "aot_abort_class_if_exception"
            | "aot_mark_parent_complete"
            | "aot_register_class_drop" => ("deallocation", caps.deallocation),
            "aot_throw_exception"
            | "aot_has_exception"
            | "aot_get_exception"
            | "aot_make_error"
            | "aot_assert"
            | "aot_assert_eq"
            | "aot_assert_ne" => ("exceptions", caps.exceptions),
            "aot_clock" | "aot_date_now" => ("time", caps.time),
            "aot_parallel_for_each" => ("threads", caps.threads),
            "aot_input" | "aot_input_mock" => ("file_io / stdio", caps.file_io),
            "aot_alloc"
            | "aot_live_handles"
            | "aot_len"
            | "aot_unbox"
            | "aot_unbox_int"
            | "aot_call_method"
            | "aot_instanceof"
            | "aot_contains"
            | "aot_typeof"
            | "aot_sizeof"
            | "aot_wrap_ptr"
            | "aot_format_value"
            | "aot_value_eq"
            | "aot_value_strict_eq"
            | "aot_spread"
            | "aot_value_to_string_cstr"
            | "aot_to_string"
            | "aot_to_int"
            | "aot_to_float"
            | "aot_to_bool"
            | "aot_print_with_options" => ("allocation / dynamic runtime", caps.allocation),
            s if s.starts_with("aot_make_")
                || s.starts_with("aot_array_")
                || s.starts_with("aot_object_")
                || s.starts_with("aot_set_")
                || s.starts_with("aot_get_")
                || s.starts_with("aot_slice_")
                || s.starts_with("aot_string_")
                || s.starts_with("aot_register_")
                || s.starts_with("aot_collections_")
                || s.starts_with("adesh_rt_") =>
            {
                ("allocation / dynamic runtime", caps.allocation)
            }
            _ => ("full native runtime", false),
        };
        if !required.1 {
            self.unsupported(format!(
                "runtime helper `{symbol}` requires capability `{}` which is unsupported under `{}` for target `{}` ({})",
                required.0,
                caps.profile.as_str(),
                self.target.triple_string(),
                desc.architecture_name,
            ));
            return false;
        }
        true
    }

    /// Runtime helpers whose C prototype takes 64-bit integer parameters.
    /// A 32-bit target lowers every scalar to one 4-byte slot, so calling such
    /// a helper directly would hand it the next stack word as the upper half.
    /// Returns, per parameter, `Some(true)` for a sign-extended 64-bit value,
    /// `Some(false)` for a zero-extended one and `None` for a one-slot value.
    fn wide_helper_params(symbol: &str) -> Option<&'static [Option<bool>]> {
        match symbol {
            "aot_print_cstr" | "adesh_native_print_cstr" => Some(&[None, Some(false)]),
            "aot_print_i64" => Some(&[Some(true), Some(false)]),
            "aot_print_u64" | "aot_print_bool" => Some(&[Some(false), Some(false)]),
            _ => None,
        }
    }

    /// Expand narrow values into the two-slot `int64_t`/`uint64_t` shape the
    /// i386 C ABI expects (low word first, then the extension word).
    fn marshal_wide_helper_args(
        &mut self,
        symbol: &str,
        args: &[(VirtualRegister, RegisterClass)],
    ) -> Option<Vec<(VirtualRegister, RegisterClass)>> {
        if self.target.architecture != Architecture::X86 {
            return None;
        }
        let params = Self::wide_helper_params(symbol)?;
        if args.len() != params.len() {
            self.unsupported(format!(
                "wide helper `{symbol}` expected {} arguments, got {}",
                params.len(),
                args.len()
            ));
            return None;
        }
        let mut expanded = Vec::with_capacity(args.len() * 2);
        for (index, &(value, class)) in args.iter().enumerate() {
            expanded.push((value, class));
            let Some(signed) = params.get(index).copied().flatten() else {
                continue;
            };
            if class != RegisterClass::Gpr {
                self.unsupported(format!(
                    "wide helper `{symbol}` argument {} expected GPR value for 64-bit marshalling",
                    index
                ));
                return None;
            }
            let high = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(high)),
                src: if signed {
                    MachineOperand::Register(MachineRegister::Virtual(value))
                } else {
                    MachineOperand::Immediate(0)
                },
            });
            if signed {
                self.emit(MachineInstruction::Sar {
                    dst: MachineOperand::Register(MachineRegister::Virtual(high)),
                    src: MachineOperand::Immediate(31),
                });
            }
            expanded.push((high, RegisterClass::Gpr));
        }
        Some(expanded)
    }

    pub fn emit_call_with_typed_args_and_pops(
        &mut self,
        symbol: &str,
        args: &[(VirtualRegister, RegisterClass)],
        callee_pops_bytes: i32,
    ) {
        if !self.check_runtime_capability_for_call(symbol) {
            return;
        }
        self.prepare_eh_for_call(Some(symbol));
        if !self.module.functions.iter().any(|f| f.name == symbol)
            && !self.module.imports.contains(&symbol.to_string())
        {
            self.module.imports.push(symbol.to_string());
        }

        let marshalled_args;
        let args = match self.marshal_wide_helper_args(symbol, args) {
            Some(expanded) => {
                marshalled_args = expanded;
                &marshalled_args[..]
            }
            None => args,
        };

        let stack_base = self.stack_pointer_reg();
        let has_wide_avr_arg = self.has_legalized_32bit()
            && args.iter().any(|(v, _)| self.func.vreg_width(*v, 2) == 4);
        let (moves, total) = if has_wide_avr_arg {
            let abi_args: Vec<(VirtualRegister, AbiType)> = args
                .iter()
                .map(|&(v, _)| {
                    let ty = if self.func.vreg_width(v, 2) == 4 {
                        AbiType::i32()
                    } else {
                        AbiType::i16()
                    };
                    (v, ty)
                })
                .collect();
            resolve_abi_call_arguments(self.call_conv.as_ref(), &abi_args, stack_base)
                .expect("32-bit call argument resolution")
        } else {
            resolve_call_arguments(self.call_conv.as_ref(), args, stack_base)
                .expect("call argument resolution")
        };

        if total > 0 {
            // Reserve outgoing argument area
            if self.is_dsp56000() {
                self.emit(MachineInstruction::Add {
                    dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                    src: MachineOperand::Immediate(total as i64),
                });
            } else {
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                    src: MachineOperand::Immediate(total as i64),
                });
            }
        }

        // Emit resolved parallel moves for arguments
        for inst in moves {
            self.emit(inst);
        }

        // SysV AMD64: variadic callees read %al as the XMM count. Integer-only
        // calls (printf with ints) still need AL=0; omitting it is UB.
        if self.foreign_variadic.contains(symbol)
            && matches!(self.target.architecture, Architecture::X86_64)
            && !matches!(self.target.operating_system, OperatingSystem::Windows)
        {
            let fp_count = args
                .iter()
                .filter(|(_, class)| *class == RegisterClass::Float)
                .count() as i64;
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
                src: MachineOperand::Immediate(fp_count),
            });
        }

        self.emit(MachineInstruction::Call {
            target: MachineOperand::Symbol(symbol.to_string()),
            num_args: args.len(),
        });

        let restore = total - callee_pops_bytes;
        if restore > 0 {
            if self.is_dsp56000() {
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                    src: MachineOperand::Immediate(restore as i64),
                });
            } else {
                self.emit(MachineInstruction::Add {
                    dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                    src: MachineOperand::Immediate(restore as i64),
                });
            }
        } else if restore < 0 {
            if self.is_dsp56000() {
                self.emit(MachineInstruction::Add {
                    dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                    src: MachineOperand::Immediate((-restore) as i64),
                });
            } else {
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                    src: MachineOperand::Immediate((-restore) as i64),
                });
            }
        }
    }

    /// Coerce a lowered value into an f64 FP vreg (GPR ints are converted
    /// with a signed FCvt; FP vregs pass through unchanged).
    fn coerce_to_f64(&mut self, vreg: VirtualRegister) -> VirtualRegister {
        if self.func.vreg_class(vreg) == RegisterClass::Float {
            return vreg;
        }
        let fp = self.func.alloc_fp_vreg();
        self.emit(MachineInstruction::FCvtIntToFloat {
            dst: MachineOperand::Register(MachineRegister::Virtual(fp)),
            src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
            is_f64: true,
            is_signed: true,
        });
        fp
    }

    fn is_expr_signed_int(&self, expr: &HirExpr) -> bool {
        let ty = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
        !matches!(
            ty,
            Some(
                HirType::U8
                    | HirType::U16
                    | HirType::U32
                    | HirType::U64
                    | HirType::U128
                    | HirType::Bool
                    | HirType::Char
            )
        )
    }

    /// Reading `target` gave a copy of a nested container, and `child` holds
    /// that copy after a change. Store it back into the container it came
    /// from, and that one into its own container, up to the variable.
    fn write_back_nested(&mut self, target: &HirExpr, child: VirtualRegister) {
        match target {
            HirExpr::Index(parent_expr, index_expr) => {
                if self.is_raw_pointer_expr(parent_expr) {
                    return;
                }
                let parent_reg = self.lower_expression(parent_expr);
                let index_handle = self.lower_to_handle(index_expr);
                self.emit_call_with_args("aot_set_index", &[parent_reg, index_handle, child]);
                self.emit_index_error_check();
                self.write_back_nested(parent_expr, parent_reg);
            }
            HirExpr::MemberAccess(parent_expr, field) if self.is_stored_place(parent_expr) => {
                let parent_reg = self.lower_expression(parent_expr);
                let str_idx = self.module.add_string(field);
                let name_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(name_reg)),
                    src: MachineOperand::Symbol(format!("__str_{str_idx}")),
                });
                self.emit_call_with_args("aot_write_back_field", &[parent_reg, name_reg, child]);
                self.write_back_nested(parent_expr, parent_reg);
            }
            _ => {}
        }
    }

    /// Whether `expr` names storage: a variable, or a field or element of one
    /// that can be read twice without side effects.
    fn is_stored_place(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::This => true,
            HirExpr::LoadVar(name) => {
                self.local_vars.contains_key(name)
                    || self.captured_vars.contains_key(name)
                    || self.global_for(name).is_some()
            }
            HirExpr::MemberAccess(parent, _) => self.is_stored_place(parent),
            HirExpr::Index(parent, index) => {
                self.is_stored_place(parent)
                    && matches!(&**index, HirExpr::LoadVar(_) | HirExpr::Literal(_))
            }
            _ => false,
        }
    }

    /// [`Self::write_back_nested`] after a method may have changed `receiver`.
    fn write_back_receiver(&mut self, receiver: &HirExpr, value: VirtualRegister) {
        if matches!(receiver, HirExpr::MemberAccess(..) | HirExpr::Index(..))
            && self.is_stored_place(receiver)
        {
            self.write_back_nested(receiver, value);
        }
    }

    /// Lower call arguments to raw words or float registers. Each callee then
    /// needs [`Self::coerce_arguments`].
    fn lower_arguments(&mut self, args: &[HirExpr]) -> Vec<VirtualRegister> {
        args.iter()
            .map(|arg| {
                if matches!(self.infer_expr_type(arg), Some(HirType::String)) {
                    self.lower_to_handle(arg)
                } else {
                    self.lower_expression(arg)
                }
            })
            .collect()
    }

    /// Convert lowered arguments to what the parameters of `callee` expect.
    fn coerce_arguments(
        &mut self,
        callee: &str,
        args: &[HirExpr],
        values: &[VirtualRegister],
    ) -> Vec<VirtualRegister> {
        let params = self.fn_signatures.get(callee).map(|(p, _)| p.clone());
        args.iter()
            .zip(values)
            .enumerate()
            .map(|(i, (arg, value))| {
                let param = params.as_ref().and_then(|p| p.get(i));
                self.coerce_argument(arg, *value, param)
            })
            .collect()
    }

    /// Bring an argument into the register class and format of the parameter
    /// it is passed to. `param` is `None` or an integer type for a parameter
    /// without annotation, which arrives in an integer register.
    fn coerce_argument(
        &mut self,
        arg: &HirExpr,
        value: VirtualRegister,
        param: Option<&HirType>,
    ) -> VirtualRegister {
        let in_fp = self.func.vreg_class(value) == RegisterClass::Float;
        if is_float_type(param) {
            let single = is_f32_type(param);
            if !in_fp {
                return self.numeric_operand_to_float(arg, value, single);
            }
            if single == self.is_expr_f32(arg) {
                return value;
            }
            let converted = self.func.alloc_fp_vreg();
            self.emit(MachineInstruction::FCvtFloatToFloat {
                dst: MachineOperand::Register(MachineRegister::Virtual(converted)),
                src: MachineOperand::Register(MachineRegister::Virtual(value)),
                to_f64: !single,
            });
            converted
        } else if in_fp {
            self.wrap_vreg_to_handle(arg, value)
        } else {
            value
        }
    }

    fn numeric_operand_to_float(
        &mut self,
        expr: &HirExpr,
        vreg: VirtualRegister,
        single: bool,
    ) -> VirtualRegister {
        let out = self.func.alloc_fp_vreg();
        if self.is_guaranteed_raw_scalar(expr) {
            let is_signed = self.is_expr_signed_int(expr);
            self.emit(MachineInstruction::FCvtIntToFloat {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                is_f64: !single,
                is_signed,
            });
        } else {
            // Untyped callback parameters can contain boxed floats as well
            // as integers. Converting their handle bits changes the value.
            let handle = self.wrap_vreg_to_handle(expr, vreg);
            self.emit_call_with_args("aot_to_float", &[handle]);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister::xmm(0))),
            });
            if single {
                let narrowed = self.func.alloc_fp_vreg();
                self.emit(MachineInstruction::FCvtFloatToFloat {
                    dst: MachineOperand::Register(MachineRegister::Virtual(narrowed)),
                    src: MachineOperand::Register(MachineRegister::Virtual(out)),
                    to_f64: false,
                });
                return narrowed;
            }
        }
        out
    }

    /// Convert an initializer to the representation a declared float type
    /// expects: f32 slots hold single precision, f64 slots double precision,
    /// and integer initializers of float declarations are converted.
    fn coerce_to_declared_float(
        &mut self,
        declared: Option<&HirType>,
        expr: &HirExpr,
        vreg: VirtualRegister,
    ) -> VirtualRegister {
        let to_single = match declared {
            Some(HirType::F32) => true,
            Some(HirType::F64 | HirType::Float) => false,
            _ => return vreg,
        };
        if to_single && self.target.architecture == Architecture::X86 {
            self.unsupported("32-bit float (`f32`) on i686 (only `f64` is supported)");
        }
        if self.func.vreg_class(vreg) == RegisterClass::Float {
            if self.is_expr_f32(expr) == to_single {
                return vreg;
            }
            let out = self.func.alloc_fp_vreg();
            self.emit(MachineInstruction::FCvtFloatToFloat {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                to_f64: !to_single,
            });
            return out;
        }
        let inferred = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
        let is_int = matches!(
            inferred,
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
        );
        if inferred.is_none() && matches!(expr, HirExpr::Call(..)) {
            // The result of an untyped function is an integer or a handle.
            return self.numeric_operand_to_float(expr, vreg, to_single);
        }
        if !is_int {
            return vreg;
        }
        let is_signed = self.is_expr_signed_int(expr);
        let out = self.func.alloc_fp_vreg();
        self.emit(MachineInstruction::FCvtIntToFloat {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
            is_f64: !to_single,
            is_signed,
        });
        out
    }

    /// Reinterpret IEEE float bits held in a GPR as an FP vreg (movq → XMM).
    /// Used after `aot_get_index_i64_unboxed` so `aot_print_f64` / FAdd see an
    /// XMM operand instead of a GPR (SysV would otherwise pass bits in rdi).
    pub(super) fn bitcast_gpr_bits_to_fp(&mut self, vreg: VirtualRegister) -> VirtualRegister {
        if self.func.vreg_class(vreg) == RegisterClass::Float {
            return vreg;
        }
        let fp = self.func.alloc_fp_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(fp)),
            src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
        });
        fp
    }

    /// Infer the static element type of `target[index_expr]`, unwrapping
    /// borrows and selecting the tuple slot when the index is constant.
    fn index_elem_type(&self, target: &HirExpr, index_expr: &HirExpr) -> Option<HirType> {
        match self.infer_expr_type(target) {
            Some(HirType::Array(elem, _)) => Some(*elem),
            Some(HirType::Tuple(elems)) => tuple_elem_type_at(&elems, index_expr),
            Some(HirType::Borrow(inner, _))
            | Some(HirType::BorrowImmut(inner))
            | Some(HirType::BorrowMut(inner)) => match *inner {
                HirType::Array(elem, _) => Some(*elem),
                HirType::Tuple(elems) => tuple_elem_type_at(&elems, index_expr),
                other => Some(other),
            },
            other => other,
        }
    }

    /// Declared element type of an array expression.
    fn array_elem_type(&self, array: &HirExpr) -> Option<HirType> {
        let mut ty = self.infer_expr_type(array)?;
        while let HirType::Borrow(inner, _)
        | HirType::BorrowImmut(inner)
        | HirType::BorrowMut(inner) = ty
        {
            ty = *inner;
        }
        match ty {
            HirType::Array(elem, _) => Some(*elem),
            _ => None,
        }
    }

    /// Box `value` for storage in an array of `elem`. A value that `elem`
    /// cannot represent raises an error, because reads assume it fits.
    fn lower_element(&mut self, value: &HirExpr, elem: &HirType) -> VirtualRegister {
        let boxing = match elem {
            HirType::U8 => "aot_make_u8",
            HirType::U16 => "aot_make_u16",
            HirType::U32 => "aot_make_u32",
            HirType::I8 => "aot_make_i8",
            HirType::I16 => "aot_make_i16",
            HirType::I32 => "aot_make_i32",
            _ => return self.lower_to_handle(value),
        };
        if !self.is_int_word(value) || self.is_bigint_expr(value) {
            return self.lower_to_handle(value);
        }
        let word = self.lower_expression(value);
        self.emit_int_store_check(value, word, elem);
        self.emit_call_with_args(boxing, &[word]);
        let handle = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(handle)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        handle
    }

    /// When `container[index]` yields a float element, unboxed payload is IEEE
    /// bits in a GPR — promote to an FP vreg so typed float ABI/ops work.
    fn maybe_bitcast_index_float_result(
        &mut self,
        target: &HirExpr,
        index_expr: &HirExpr,
        out_reg: VirtualRegister,
    ) -> VirtualRegister {
        if is_float_type(self.index_elem_type(target, index_expr).as_ref()) {
            self.bitcast_gpr_bits_to_fp(out_reg)
        } else {
            out_reg
        }
    }

    /// Call a float boxing helper (`aot_make_f32`/`aot_make_f64`). Both take a
    /// C `f64`, which the ABI passes in an FP register, so the value must be
    /// in an FP vreg holding double precision. `single` marks a source that
    /// holds f32 bits (FP vreg or raw GPR bits) and needs widening first.
    fn emit_box_float_call(&mut self, symbol: &str, vreg: VirtualRegister, single: bool) {
        let fp = if self.func.vreg_class(vreg) == RegisterClass::Float {
            vreg
        } else {
            self.bitcast_gpr_bits_to_fp(vreg)
        };
        let fp = if single {
            let wide = self.func.alloc_fp_vreg();
            self.emit(MachineInstruction::FCvtFloatToFloat {
                dst: MachineOperand::Register(MachineRegister::Virtual(wide)),
                src: MachineOperand::Register(MachineRegister::Virtual(fp)),
                to_f64: true,
            });
            wide
        } else {
            fp
        };
        self.emit_call_with_typed_args(symbol, &[(fp, RegisterClass::Float)]);
    }

    /// Call the runtime f64 math dispatcher `aot_math_f64(op, x, y)` and
    /// return the f64 result vreg (result arrives in XMM0).
    fn emit_math_f64(
        &mut self,
        op_code: i64,
        x: VirtualRegister,
        y: VirtualRegister,
    ) -> VirtualRegister {
        let op_vreg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(op_vreg)),
            src: MachineOperand::Immediate(op_code),
        });
        self.emit_call_with_typed_args(
            "aot_math_f64",
            &[
                (op_vreg, RegisterClass::Gpr),
                (x, RegisterClass::Float),
                (y, RegisterClass::Float),
            ],
        );
        let res = self.func.alloc_fp_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(res)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister::xmm(0))),
        });
        res
    }

    fn resolve_stdlib_call_spec(
        &self,
        module: NativeStdlibModule,
        method: &str,
        args: &[HirExpr],
    ) -> Option<StdlibCallSpec> {
        use StdlibArgKind::{Handle, Int};
        use StdlibRetKind as R;
        // ATP listen/connect/send overloads by arity.
        // Two-argument `listen` / `connect` are the object API. Do not bind
        // them to the integer handle ABI: `server.localPort()` is a method
        // call, and a raw handle unpacks as an integer that has no methods.
        if module == NativeStdlibModule::Atp {
            match (method, args.len()) {
                ("listen_host_port" | "listenHostPort", 2) => {
                    return Some(StdlibCallSpec {
                        symbol: "adesh_std_atp_listen_host_port",
                        args: &[Handle, Int],
                        ret: R::Int,
                    });
                }
                ("connect_host_port" | "connectHostPort", 2) => {
                    return Some(StdlibCallSpec {
                        symbol: "adesh_std_atp_connect_host_port",
                        args: &[Handle, Int],
                        ret: R::Int,
                    });
                }
                ("send", 2) => {
                    return Some(StdlibCallSpec {
                        symbol: "adesh_std_atp_send",
                        args: &[Int, Handle],
                        ret: R::Int,
                    });
                }
                ("send", 3) => {
                    return Some(StdlibCallSpec {
                        symbol: "adesh_std_atp_send_ex",
                        args: &[Int, Handle, Int],
                        ret: R::Int,
                    });
                }
                _ => {}
            }
        }
        let arg0_is_float = args
            .first()
            .and_then(|a| self.infer_expr_type(a))
            .map(|t| matches!(t, HirType::Float | HirType::F32 | HirType::F64));
        let spec = stdlib_call_spec(module, method, arg0_is_float)?;
        if matches!(module, NativeStdlibModule::Math)
            && matches!(method, "min" | "max")
            && args.len() != spec.args.len()
        {
            return None;
        }
        Some(spec)
    }

    fn emit_stdlib_call(&mut self, spec: StdlibCallSpec, args: &[HirExpr]) -> VirtualRegister {
        if args.len() != spec.args.len() {
            self.unsupported(format!(
                "standard library function `{}` expects {} argument(s), got {}",
                spec.symbol,
                spec.args.len(),
                args.len()
            ));
            let zero = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(zero)),
                src: MachineOperand::Immediate(0),
            });
            return zero;
        }

        let mut arg_regs = Vec::with_capacity(args.len());
        for (arg, kind) in args.iter().zip(spec.args.iter()) {
            let reg = match kind {
                StdlibArgKind::Handle => self.lower_to_handle(arg),
                StdlibArgKind::Int => self.lower_expression(arg),
                StdlibArgKind::Float => {
                    let r = self.lower_expression(arg);
                    self.coerce_to_f64(r)
                }
            };
            arg_regs.push(reg);
        }

        self.emit_call_with_args(spec.symbol, &arg_regs);
        // A successful channel send takes ownership of a unique instance.
        // Clear the sender slot so scope exit does not destroy it again.
        if matches!(
            spec.symbol,
            "adesh_std_channel_send"
                | "adesh_std_channel_try_send"
                | "adesh_std_channel_oneshot_send"
        ) && let Some(HirExpr::LoadVar(name)) = args.get(1)
            && let Some(&(slot, ref ty)) = self.local_vars.get(name)
            && matches!(ty.as_ref(), Some(HirType::Instance(_) | HirType::Class(_)))
        {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Immediate(0),
            });
        }
        if matches!(spec.ret, StdlibRetKind::Float) {
            let fp_out = self.func.alloc_fp_vreg();
            let ret_phys = self.fp_return_reg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fp_out)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            });
            fp_out
        } else {
            let out = self.func.alloc_vreg();
            let ret_phys = self.return_reg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            });
            out
        }
    }

    /// Context-aware type inference. Improves on the free
    /// `infer_hir_expr_type` by resolving:
    /// - `LoadVar` against the local variable table, so `let x = 1.5` makes
    ///   `x` a Float (the free function returned None here, and float
    ///   arithmetic through variables silently compiled to integer ops), and
    /// - direct calls against `fn_signatures`.
    pub fn infer_expr_type(&self, expr: &HirExpr) -> Option<HirType> {
        if self.is_bigint_expr(expr) {
            // A handle, unlike any static number type.
            return None;
        }
        match expr {
            HirExpr::LoadVar(name) => self.var_type(name),
            HirExpr::NewInstance(name, _) => {
                Some(HirType::Instance(self.resolve_instance_class_name(name)))
            }
            HirExpr::StructLiteral(name, _) => {
                Some(HirType::Instance(clean_type_name(name).to_string()))
            }
            HirExpr::MethodCall(target, method, args) if matches!(&**target, HirExpr::LoadVar(name) if self.scope.async_stdlib_aliases.contains(name)) =>
            {
                if let HirExpr::LoadVar(alias) = &**target
                    && let Some(&stdlib_mod) = self.scope.stdlib_aliases.get(alias)
                    && let Some(spec) = self.resolve_stdlib_call_spec(stdlib_mod, method, args)
                {
                    return Some(stdlib_ret_to_hir_type(spec.ret));
                }
                None
            }
            HirExpr::MethodCall(target, method, _) if matches!(&**target, HirExpr::LoadVar(name) if matches!(name.as_str(), "std" | "Std" | "STD")) => {
                if method == "bit_test" {
                    Some(HirType::Bool)
                } else {
                    Some(HirType::Int)
                }
            }
            HirExpr::MemberAccess(_, field)
                if matches!(field.as_str(), "tag" | "__enum" | "__tag") =>
            {
                Some(HirType::String)
            }
            // Positional tuple fields `t.0` / `t.1` take the tuple element
            // type when known; untyped tuple params fall back to `Int`.
            HirExpr::MemberAccess(target, field) if field.parse::<usize>().is_ok() => {
                let idx = field.parse::<usize>().unwrap();
                match self.infer_expr_type(target) {
                    Some(HirType::Tuple(elems)) => elems.get(idx).cloned(),
                    _ => Some(HirType::Int),
                }
            }
            // POD / class field types: needed so `pair.a + pair.b` uses a
            // machine Add instead of `aot_wrap_ptr`/`aot_value_add` (i686
            // Profile A refuses those helpers).
            HirExpr::MemberAccess(target, field) => {
                if let HirExpr::LoadVar(name) = &**target {
                    if !self.local_vars.contains_key(name)
                        && !self.captured_vars.contains_key(name)
                        && matches!(
                            self.scope.stdlib_aliases.get(name),
                            Some(&NativeStdlibModule::Math)
                        )
                        && matches!(
                            field.as_str(),
                            "PI" | "E" | "TAU" | "SQRT2" | "LN2" | "LN10"
                        )
                    {
                        return Some(HirType::Float);
                    }
                }
                if let Some(HirType::Class(struct_name) | HirType::Instance(struct_name)) =
                    self.infer_expr_type(target)
                {
                    if let Some(fields) = self.scope.struct_fields.get(&struct_name) {
                        if let Some(ty) = fields.get(field) {
                            return Some(ty.clone());
                        }
                    }
                    if let Some(layout) = self.pod_layouts.get(&struct_name) {
                        if let Some((_, _, bit_width)) =
                            layout.fields.iter().find(|(f, _, _)| f == field)
                        {
                            return Some(match *bit_width {
                                8 => HirType::U8,
                                16 => HirType::U16,
                                32 => HirType::I32,
                                64 => HirType::I64,
                                _ => HirType::Int,
                            });
                        }
                    }
                    if let Some(fields) = self.scope.struct_fields.get(&struct_name) {
                        if let Some(ty) = fields.get(field) {
                            return Some(ty.clone());
                        }
                    }
                }
                None
            }
            HirExpr::MethodCall(target, method, _)
                if matches!(&**target, HirExpr::LoadVar(name) if name == "Date")
                    && method == "now" =>
            {
                Some(HirType::Int)
            }
            HirExpr::MethodCall(_, method, _) if method == "toISOString" => Some(HirType::String),
            HirExpr::MethodCall(target, method, args)
                if args.len() == 1
                    && ExplicitIntOp::from_method(method).is_some()
                    && (!self.scope.method_owners.contains_key(method)
                        || self.is_int_word(target)) =>
            {
                self.infer_expr_type(target)
            }
            // Primitive collection/string queries return raw ints after aot_unbox.
            HirExpr::MethodCall(_, method, _)
                if matches!(
                    method.as_str(),
                    "len" | "length" | "capacity" | "indexOf" | "lastIndexOf" | "charCodeAt"
                ) =>
            {
                Some(HirType::Int)
            }
            HirExpr::MethodCall(_, method, _)
                if matches!(
                    method.as_str(),
                    "startsWith" | "endsWith" | "includes" | "contains" | "isEmpty" | "is_empty"
                ) =>
            {
                Some(HirType::Bool)
            }
            HirExpr::MethodCall(_, method, _)
                if matches!(
                    method.as_str(),
                    "getTime"
                        | "getFullYear"
                        | "getMonth"
                        | "getDate"
                        | "getHours"
                        | "getMinutes"
                        | "getSeconds"
                        | "getMilliseconds"
                        | "getDay"
                        | "getUTCFullYear"
                        | "getUTCMonth"
                        | "getUTCDate"
                        | "getUTCHours"
                        | "getUTCMinutes"
                        | "getUTCSeconds"
                        | "getUTCMilliseconds"
                        | "getUTCDay"
                ) =>
            {
                Some(HirType::Int)
            }
            HirExpr::MethodCall(_, method, _)
                if matches!(method.as_str(), "strong_count" | "weak_count") =>
            {
                Some(HirType::Int)
            }
            HirExpr::MethodCall(_, method, _) if method == "is_alive" => Some(HirType::Bool),
            HirExpr::MethodCall(target, method, _) if method == "upgrade" => {
                match self.infer_expr_type(target) {
                    Some(HirType::Weak(inner)) | Some(HirType::Shared(inner)) => {
                        Some(HirType::Shared(inner))
                    }
                    _ => Some(HirType::Shared(Box::new(HirType::Any))),
                }
            }
            HirExpr::MethodCall(_, method, _) if self.scope.method_owners.contains_key(method) => {
                let owners = &self.scope.method_owners[method];
                let mut rets = owners.iter().map(|o| {
                    self.fn_signatures
                        .get(&format!("{}_{}", o, method))
                        .and_then(|(_, r)| r.clone())
                });
                let first = rets.next().flatten()?;
                rets.all(|r| r.as_ref() == Some(&first)).then_some(first)
            }
            HirExpr::Call(callee, args, _) => {
                if let HirExpr::MemberAccess(target, method) = &**callee
                    && let HirExpr::LoadVar(alias) = &**target
                    && self.scope.async_stdlib_aliases.contains(alias)
                    && let Some(&stdlib_mod) = self.scope.stdlib_aliases.get(alias)
                    && let Some(spec) = self.resolve_stdlib_call_spec(stdlib_mod, method, args)
                {
                    return Some(stdlib_ret_to_hir_type(spec.ret));
                }
                if let HirExpr::LoadVar(fn_name) = &**callee {
                    if let Some((stdlib_mod, method)) = self.scope.stdlib_named_fns.get(fn_name)
                        && let Some(spec) = self.resolve_stdlib_call_spec(*stdlib_mod, method, args)
                    {
                        return Some(stdlib_ret_to_hir_type(spec.ret));
                    }
                    if let Some((_, ret)) = self.fn_signatures.get(fn_name) {
                        return ret.clone();
                    }
                    if matches!(
                        fn_name.as_str(),
                        "concat" | "str_concat" | "str" | "string" | "String"
                    ) {
                        return Some(HirType::String);
                    }
                    // Free `len`/`capacity` return raw i64 (aot_len); without
                    // this, print treats 0 as a null handle.
                    if matches!(
                        fn_name.as_str(),
                        "len" | "length" | "capacity" | "metadata_size"
                    ) {
                        return Some(HirType::Int);
                    }
                }
                infer_hir_expr_type(expr)
            }
            HirExpr::Await(inner) => match self.infer_expr_type(inner) {
                Some(HirType::Promise(inner_ty)) => Some(*inner_ty),
                other => other,
            },
            HirExpr::Spawn(inner) => self.infer_expr_type(inner),
            HirExpr::Conditional(_, then_b, else_b) => {
                let then_ty = self.infer_expr_type(then_b);
                let else_ty = self.infer_expr_type(else_b);
                let is_number = |t: &Option<HirType>| {
                    t.as_ref().is_some_and(is_word_int_type) || is_float_type(t.as_ref())
                };
                if then_ty == else_ty {
                    then_ty
                } else if !is_number(&then_ty) || !is_number(&else_ty) {
                    // The arms agree on nothing but being dynamic values.
                    None
                } else if is_float_type(then_ty.as_ref()) || is_float_type(else_ty.as_ref()) {
                    // An integer arm keeps its own type at run time.
                    (is_float_type(then_ty.as_ref()) && is_float_type(else_ty.as_ref()))
                        .then_some(HirType::Float)
                } else {
                    Some(self.int_result_type(then_b, else_b))
                }
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                if matches!(
                    op,
                    BinOp::Eq
                        | BinOp::StrictEq
                        | BinOp::Ne
                        | BinOp::StrictNe
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                        | BinOp::In
                        | BinOp::Instanceof
                ) {
                    return Some(HirType::Bool);
                }
                if matches!(op, BinOp::Div)
                    && matches!(
                        rhs.as_ref(),
                        HirExpr::Literal(
                            HirLiteral::Int(0)
                                | HirLiteral::I64(0)
                                | HirLiteral::I32(0)
                                | HirLiteral::U64(0)
                                | HirLiteral::U32(0)
                        )
                    )
                {
                    return Some(HirType::Float);
                }
                let l = self.infer_expr_type(lhs);
                let r = self.infer_expr_type(rhs);
                if matches!(op, BinOp::Add)
                    && (matches!(l, Some(HirType::String)) || matches!(r, Some(HirType::String)))
                {
                    return Some(HirType::String);
                }
                if matches!(op, BinOp::NullCoalesce) && matches!(l.as_ref(), Some(HirType::Null)) {
                    return r;
                }
                if matches!(op, BinOp::And | BinOp::Or) {
                    if matches!(l, Some(HirType::Bool)) && matches!(r, Some(HirType::Bool)) {
                        return Some(HirType::Bool);
                    }
                    // These operators return one of their operands. Preserve
                    // the common type where possible, and use a floating
                    // result when either arm is floating-point.
                    if matches!(l, Some(HirType::Float | HirType::F64))
                        || matches!(r, Some(HirType::Float | HirType::F64))
                    {
                        return Some(HirType::Float);
                    }
                    if matches!(l, Some(HirType::F32)) || matches!(r, Some(HirType::F32)) {
                        return Some(HirType::F32);
                    }
                    return if l == r { l } else { None };
                }
                if self.checks_overflow()
                    && l != r
                    && l.as_ref().is_some_and(is_word_int_type)
                    && r.as_ref().is_some_and(is_word_int_type)
                {
                    return Some(self.int_result_type(lhs, rhs));
                }
                if matches!(l, Some(HirType::Float | HirType::F64))
                    || matches!(r, Some(HirType::Float | HirType::F64))
                {
                    return Some(HirType::Float);
                }
                if matches!(l, Some(HirType::F32)) || matches!(r, Some(HirType::F32)) {
                    return Some(HirType::F32);
                }
                let is_untyped = |t: &Option<HirType>| !is_scalar_number_type(t.as_ref());
                if self.checks_overflow()
                    && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
                    && is_untyped(&l) != is_untyped(&r)
                {
                    // The untyped side may turn out to be a float or a string.
                    return None;
                }
                l.or(r)
            }
            HirExpr::UnaryOp(op, inner) => {
                if matches!(op, UnaryOp::Not) {
                    return Some(HirType::Bool);
                }
                if matches!(op, UnaryOp::Typeof) {
                    return Some(HirType::String);
                }
                self.infer_expr_type(inner)
            }
            HirExpr::Borrow(inner, is_mut) => Some(HirType::Borrow(
                Box::new(self.infer_expr_type(inner).unwrap_or(HirType::Any)),
                *is_mut,
            )),
            HirExpr::BorrowImmut(inner) => Some(HirType::BorrowImmut(Box::new(
                self.infer_expr_type(inner).unwrap_or(HirType::Any),
            ))),
            HirExpr::BorrowMut(inner) => Some(HirType::BorrowMut(Box::new(
                self.infer_expr_type(inner).unwrap_or(HirType::Any),
            ))),
            HirExpr::Deref(inner) => match self.infer_expr_type(inner) {
                Some(HirType::Borrow(t, _))
                | Some(HirType::BorrowImmut(t))
                | Some(HirType::BorrowMut(t)) => Some(*t),
                _ => infer_hir_expr_type(expr),
            },
            // Array/tuple indexing returns the element type as a raw unboxed
            // scalar after `aot_unbox` (see HirExpr::Index lowering). Without
            // this, `let a = arr[i]` records no type and `a == 16` wraps via
            // `aot_wrap_ptr` → value-eq fails against Int handles.
            // Heterogeneous tuples must use the *indexed* element type (or
            // Any) — assuming elems[0] corrupts `pair[1]` string handles.
            HirExpr::Index(target, index) => match self.infer_expr_type(target) {
                Some(HirType::Array(elem, _)) => Some(*elem),
                Some(HirType::Tuple(elems)) => tuple_elem_type_at(&elems, index),
                Some(HirType::Borrow(inner, _))
                | Some(HirType::BorrowImmut(inner))
                | Some(HirType::BorrowMut(inner)) => match *inner {
                    HirType::Array(elem, _) => Some(*elem),
                    HirType::Tuple(elems) => tuple_elem_type_at(&elems, index),
                    other => Some(other),
                },
                other => other.or_else(|| infer_hir_expr_type(expr)),
            },
            other => infer_hir_expr_type(other),
        }
    }

    /// True when the expression is known to have an unsigned integer type
    /// (only these take the logical `>>` form; untyped ints are signed).
    pub fn is_expr_unsigned_int(&self, expr: &HirExpr) -> bool {
        matches!(
            self.infer_expr_type(expr),
            Some(HirType::U8 | HirType::U16 | HirType::U32 | HirType::U64)
        )
    }

    /// True when the expression is raw `alloc()` memory (a pointer, not a
    /// runtime-managed array handle). Raw memory is indexed with direct
    /// i64-slot loads/stores; everything else goes through the runtime's
    /// handle-based array operations.
    fn is_raw_pointer_expr(&self, expr: &HirExpr) -> bool {
        if let HirExpr::LoadVar(name) = expr
            && self.unboxed_raw_arrays.contains_key(name)
        {
            return true;
        }
        match self.infer_expr_type(expr) {
            // `*u8` / `*i32` / `*i64` (including `__alloc`) lower as
            // `HirType::Class("*...")`. Runtime-managed `[T; raw]` arrays are
            // boxed `RuntimeValue::RawArray` handles and must use
            // `aot_get_index` / `aot_set_index`.
            Some(HirType::Class(name)) if name.starts_with('*') => true,
            _ => false,
        }
    }

    /// Emit `base + index * 8` into a fresh register for raw i64-slot memory
    /// indexing. Uses explicit arithmetic (Mul/Add with register sources,
    /// the forms the backends' instruction selection supports) instead of a
    /// scaled-index memory operand so every target backend can lower it.
    fn emit_raw_index_address(
        &mut self,
        base_reg: VirtualRegister,
        index_reg: VirtualRegister,
    ) -> VirtualRegister {
        let scaled_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(scaled_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(index_reg)),
        });
        let word_bytes = self.scalar_slot_size() as i64;
        let stride_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(stride_reg)),
            src: MachineOperand::Immediate(word_bytes),
        });
        self.emit(MachineInstruction::Mul {
            dst: MachineOperand::Register(MachineRegister::Virtual(scaled_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(stride_reg)),
        });
        self.emit(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(scaled_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(base_reg)),
        });
        scaled_reg
    }

    fn emit_bigint_literal(&mut self, bi: &num_bigint::BigInt) -> VirtualRegister {
        let out_reg = self.func.alloc_vreg();
        if self.has_legalized_32bit() {
            let val = self.bigint_u64_or_abort(bi);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                src: MachineOperand::Immediate(val),
            });
            return out_reg;
        }
        let str_idx = self.module.add_string(&bi.to_string());
        let sym_name = format!("__str_{}", str_idx);
        let ptr_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
            src: MachineOperand::Symbol(sym_name),
        });
        self.emit_call_with_args("aot_bigint_from_str", &[ptr_reg]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        out_reg
    }

    pub(super) fn is_bigint_expr(&self, expr: &HirExpr) -> bool {
        if self.has_legalized_32bit() {
            return false;
        }
        match expr {
            HirExpr::Literal(HirLiteral::BigInt(_)) => true,
            HirExpr::LoadVar(name) => self.bigint_vars.contains(name),
            HirExpr::BinaryOp(lhs, op, rhs) => {
                matches!(
                    op,
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
                ) && (self.is_bigint_expr(lhs) || self.is_bigint_expr(rhs))
            }
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => self.is_bigint_expr(inner),
            _ => false,
        }
    }

    fn bigint_u64_or_abort(&mut self, value: &num_bigint::BigInt) -> i64 {
        use num_traits::ToPrimitive;
        match value.to_u64() {
            Some(value) => value as i64,
            None => {
                self.emit_abort_with_msg(
                    "panic: BigInt literal exceeds the native backend's 64-bit range",
                );
                0
            }
        }
    }

    /// Emit a runtime-abort call with a static message (the message is
    /// placed in .rodata and printed by the runtime before aborting).
    fn emit_abort_with_msg(&mut self, msg: &str) {
        let full_msg = if !self.func.name.is_empty() {
            format!("[{}] {}", self.func.name, msg)
        } else {
            msg.to_string()
        };
        let msg_idx = self.module.add_string(&full_msg);
        let msg_sym = format!("__str_{}", msg_idx);
        let msg_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(msg_reg)),
            src: MachineOperand::Symbol(msg_sym),
        });
        self.emit_call_with_args("aot_abort_str", &[msg_reg]);
    }

    /// Guard integer division against #DE faults: divisor == 0 and
    /// INT_MIN / -1 overflow (for signed division) abort loudly via the runtime
    /// instead of crashing the process with 0xC0000094.
    pub(super) fn emit_int_div_guard(
        &mut self,
        l_reg: VirtualRegister,
        r_reg: VirtualRegister,
        rhs: &HirExpr,
        is_unsigned: bool,
    ) {
        // Constant divisors that are provably safe skip the guard.
        if let Some(c) = eval_const_expr(rhs) {
            if c != 0 && (is_unsigned || c != -1) {
                return;
            }
        }
        if self.checks_overflow() {
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                rhs: MachineOperand::Immediate(0),
            });
            self.emit_error_branch(ConditionCode::Equal, adesh_runtime::ERR_DIVISION_BY_ZERO);
            if !is_unsigned {
                self.emit_min_by_minus_one_check(l_reg, r_reg);
            }
            return;
        }
        let bad_lbl = self.fresh_label("div_bad");
        let ok_lbl = self.fresh_label("div_ok");

        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: bad_lbl.clone(),
        });
        if is_unsigned {
            self.emit(MachineInstruction::Branch {
                target: ok_lbl.clone(),
            });
        } else {
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                rhs: MachineOperand::Immediate(-1),
            });
            self.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::NotEqual,
                target: ok_lbl.clone(),
            });
            let min_int_val: i64 = match self.target.architecture {
                Architecture::I8086 => {
                    if self.func.vreg_width(l_reg, 2) == 4 {
                        i32::MIN as i64
                    } else {
                        i16::MIN as i64
                    }
                }
                Architecture::Embedded(EmbeddedArchitecture::Avr) => {
                    if self.func.vreg_width(l_reg, 2) == 4 {
                        i32::MIN as i64
                    } else {
                        i16::MIN as i64
                    }
                }
                Architecture::Dsp56000 => {
                    if self.func.vreg_width(l_reg, 2) == 4 {
                        i32::MIN as i64
                    } else {
                        -(1 << 23)
                    }
                }
                Architecture::X86 => i32::MIN as i64,
                _ => i64::MIN,
            };
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                rhs: MachineOperand::Immediate(min_int_val),
            });
            self.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::NotEqual,
                target: ok_lbl.clone(),
            });
        }

        let bad_id = self.func.create_block(&bad_lbl);
        self.current_block_id = bad_id;
        self.emit_abort_with_msg("panic: integer division by zero (or INT_MIN / -1 overflow)");

        let ok_id = self.func.create_block(&ok_lbl);
        self.current_block_id = ok_id;
    }

    /// Short-circuiting `&&` / `||`: the right operand is only lowered (and
    /// its side effects only executed) when the left operand does not
    /// already decide the result. Matching the interpreter's JS-style
    /// semantics, the RESULT is the deciding operand's value (not a fresh
    /// boolean): `1 || 2` yields 1, `0 && x` yields 0.
    fn lower_logical_short_circuit(
        &mut self,
        lhs: &HirExpr,
        op: &BinOp,
        rhs: &HirExpr,
    ) -> VirtualRegister {
        let is_and = matches!(op, BinOp::And);

        let l_reg = self.lower_expression(lhs);
        let l_is_fp = self.is_expr_float(lhs, l_reg);
        let r_will_be_fp =
            matches!(self.infer_expr_type(rhs), Some(ref t) if is_float_type(Some(t)));
        let out_is_fp = l_is_fp || r_will_be_fp;
        let out_reg = if out_is_fp {
            self.func.alloc_fp_vreg()
        } else {
            self.func.alloc_vreg()
        };

        let rhs_lbl = self.fresh_label(if is_and { "and_rhs" } else { "or_rhs" });
        let end_lbl = self.fresh_label(if is_and { "and_end" } else { "or_end" });

        self.emit_truthiness_test(lhs, l_reg);
        // Left operand does not decide the result -> lower the right operand.
        // (`&&` continues when the left is truthy; `||` when falsy.)
        self.emit(MachineInstruction::BranchCc {
            cc: if is_and {
                ConditionCode::NotEqual
            } else {
                ConditionCode::Equal
            },
            target: rhs_lbl.clone(),
        });

        // Left operand decided: the result is the left operand's value.
        let l_out = if out_is_fp && !l_is_fp {
            self.coerce_to_f64(l_reg)
        } else {
            l_reg
        };
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(l_out)),
        });
        self.emit(MachineInstruction::Branch {
            target: end_lbl.clone(),
        });

        let rhs_id = self.func.create_block(&rhs_lbl);
        self.current_block_id = rhs_id;
        let r_reg = self.lower_expression(rhs);
        let r_out = if out_is_fp && self.func.vreg_class(r_reg) != RegisterClass::Float {
            self.coerce_to_f64(r_reg)
        } else {
            r_reg
        };
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(r_out)),
        });

        let end_id = self.func.create_block(&end_lbl);
        self.current_block_id = end_id;
        out_reg
    }

    /// True when `expr` is guaranteed to lower to a raw unboxed integer/bool
    /// scalar word rather than a tagged runtime handle.
    fn is_guaranteed_raw_scalar(&self, expr: &HirExpr) -> bool {
        if !self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .allocation
        {
            return true;
        }
        match expr {
            HirExpr::Literal(HirLiteral::Bool(_) | HirLiteral::Int(_) | HirLiteral::Char(_)) => {
                true
            }
            HirExpr::UnaryOp(UnaryOp::Not, _) => true,
            HirExpr::BinaryOp(_, op, _)
                if matches!(
                    op,
                    BinOp::Eq
                        | BinOp::StrictEq
                        | BinOp::Ne
                        | BinOp::StrictNe
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                        | BinOp::In
                        | BinOp::Instanceof
                ) =>
            {
                true
            }
            _ => matches!(
                self.infer_expr_type(expr),
                Some(
                    HirType::Int
                        | HirType::I64
                        | HirType::I32
                        | HirType::I16
                        | HirType::I8
                        | HirType::U64
                        | HirType::U32
                        | HirType::U16
                        | HirType::U8
                        | HirType::Char
                )
            ),
        }
    }

    /// Emit a zero-comparison truthiness test for a value (FCmp against a
    /// materialized 0.0 for floats, Compare against 0 for ints).
    fn emit_truthiness_test(&mut self, expr: &HirExpr, vreg: VirtualRegister) {
        if self.func.vreg_class(vreg) == RegisterClass::Float {
            let zero = self.func.alloc_fp_vreg();
            let size: u8 = if self.is_expr_f32(expr) { 4 } else { 8 };
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(zero)),
                src: MachineOperand::FloatImmediate(0.0),
            });
            self.emit(MachineInstruction::FCmp {
                lhs: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(zero)),
                size,
            });
        } else if self.is_guaranteed_raw_scalar(expr) {
            // Known raw scalars (including low-width targets without dynamic
            // handles and direct comparison/bool-literal results).
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                rhs: MachineOperand::Immediate(0),
            });
        } else {
            // Bool (typed or not) and untyped method results may still be boxed
            // handles; `!= 0` would treat every handle as true.
            let handle = self.wrap_vreg_to_handle(expr, vreg);
            self.emit_call_with_args("aot_to_bool", &[handle]);
            let flag = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(flag)),
                src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            });
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(flag)),
                rhs: MachineOperand::Immediate(0),
            });
        }
    }

    /// Lower one arm of `c ? a : b` to the representation of the whole
    /// expression, whose type is `ty`.
    fn lower_conditional_arm(&mut self, arm: &HirExpr, ty: Option<&HirType>) -> VirtualRegister {
        let arm_ty = self.infer_expr_type(arm);
        if is_float_type(ty) {
            let value = self.lower_expression(arm);
            return self.numeric_operand_to_float(arm, value, is_f32_type(ty));
        }
        if ty.is_some()
            || arm_ty.is_none()
            || self.is_bigint_expr(arm)
            || !self
                .target
                .arch_descriptor()
                .runtime_capabilities
                .allocation
        {
            return self.lower_expression(arm);
        }
        // Arms of different types meet as a dynamic value: a raw integer or a
        // handle that knows its own type.
        let value = self.lower_expression(arm);
        if arm_ty.as_ref().is_some_and(is_word_int_type) {
            return value;
        }
        self.wrap_vreg_to_handle(arm, value)
    }

    /// `out = left op right` on handles, whatever they hold. Integers come back
    /// as raw words, everything else as a handle.
    pub(super) fn emit_dynamic_arith(
        &mut self,
        op: BinOp,
        left: VirtualRegister,
        right: VirtualRegister,
        out: VirtualRegister,
    ) {
        let helper = match op {
            BinOp::Add => "aot_value_add",
            BinOp::Sub => "aot_value_sub",
            BinOp::Mul => "aot_value_mul",
            BinOp::Div => "aot_value_div",
            BinOp::Mod => "aot_value_mod",
            _ => unreachable!("not a dynamic arithmetic operation"),
        };
        let result = |ctx: &mut Self| {
            let ret_reg = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
            });
        };
        self.emit_call_with_args(helper, &[left, right]);
        self.emit_index_error_check();
        result(self);
        self.emit_call_with_args("aot_unbox", &[out]);
        result(self);
    }

    /// Wrap an already-lowered value vreg into a runtime handle using type
    /// knowledge. Avoids re-lowering the expression (which would run its
    /// side effects twice) and routes strings through their explicit
    /// NUL-terminated-string boxing ABI rather than guessing from raw words.
    pub(super) fn wrap_vreg_to_handle(
        &mut self,
        expr: &HirExpr,
        vreg: VirtualRegister,
    ) -> VirtualRegister {
        if self.is_bigint_expr(expr) {
            return vreg;
        }
        let inferred = self.infer_expr_type(expr);
        // A float register never holds an integer, whatever inference
        // concluded about untyped operands.
        let inferred = if self.func.vreg_class(vreg) == RegisterClass::Float
            && !matches!(inferred, Some(HirType::F32 | HirType::F64 | HirType::Float))
        {
            Some(HirType::F64)
        } else {
            inferred
        };
        let make_fn: Option<&'static str> = match inferred {
            Some(HirType::Bool) => Some("aot_make_bool"),
            Some(HirType::Char) => Some("aot_make_char"),
            Some(HirType::F32) => Some("aot_make_f32"),
            Some(HirType::Float | HirType::F64) => Some("aot_make_f64"),
            Some(HirType::String) => Some("aot_make_string"),
            Some(HirType::Int) => Some(self.signed_boxing_fn("aot_make_int")),
            Some(HirType::I8) => Some("aot_make_i8"),
            Some(HirType::I16) => Some("aot_make_i16"),
            Some(HirType::I32) => Some(self.signed_boxing_fn("aot_make_i32")),
            Some(HirType::I64) => Some(self.signed_boxing_fn("aot_make_i64")),
            Some(HirType::U8) => Some("aot_make_u8"),
            Some(HirType::U16) => Some("aot_make_u16"),
            Some(HirType::U32) => Some("aot_make_u32"),
            Some(HirType::U64) => Some("aot_make_u64"),
            _ => {
                if self.func.vreg_class(vreg) == RegisterClass::Float {
                    Some("aot_make_f64")
                } else {
                    None
                }
            }
        };
        let out = self.func.alloc_vreg();
        if let Some(f) = make_fn {
            if matches!(f, "aot_make_f32" | "aot_make_f64") {
                self.emit_box_float_call(f, vreg, f == "aot_make_f32");
            } else {
                self.emit_call_with_args(f, &[vreg]);
            }
        } else {
            // Unknown type: wrap the raw word without guessing that it is a
            // C string pointer. String pointers use the typed string path.
            self.emit_call_with_args("aot_wrap_ptr", &[vreg]);
        }
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        out
    }

    /// Store the payload of the exception just returned in the return register into
    /// `catch_err_slot`, unboxed so that ints are raw words and the catch variable
    /// behaves like any other `Any`-typed value. Strings and other heap values stay
    /// handles.
    fn emit_store_unboxed_exception_payload(&mut self, catch_err_slot: i32) {
        let payload = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(payload)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        self.emit_call_with_args("aot_unbox", &[payload]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(catch_err_slot),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
    }

    /// Emit an indirect call sequence through a register or memory location.
    pub fn emit_indirect_call_with_args(
        &mut self,
        callee_vreg: VirtualRegister,
        args: &[VirtualRegister],
    ) {
        let typed_args: Vec<(VirtualRegister, RegisterClass)> =
            args.iter().map(|&v| (v, self.func.vreg_class(v))).collect();
        self.emit_indirect_call_with_typed_args(callee_vreg, &typed_args);
    }

    pub fn emit_indirect_call_with_typed_args(
        &mut self,
        callee_vreg: VirtualRegister,
        args: &[(VirtualRegister, RegisterClass)],
    ) {
        self.prepare_eh_for_call(None);
        // The callee value is a closure fat pointer. Load the code pointer from [callee_vreg + 0].
        let code_ptr_reg = self.func.alloc_vreg();
        let ptr_size = self.scalar_slot_size() as u8;
        self.emit(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(code_ptr_reg)),
            src: MachineOperand::Memory {
                base: MachineRegister::Virtual(callee_vreg),
                offset: 0,
                index: None,
            },
            size: ptr_size,
        });

        let stack_base = self.stack_pointer_reg();
        let (moves, total) = resolve_call_arguments(self.call_conv.as_ref(), args, stack_base)
            .expect("indirect call argument resolution");

        if total > 0 {
            self.emit(MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                src: MachineOperand::Immediate(total as i64),
            });
        }

        for inst in moves {
            self.emit(inst);
        }

        // Pass callee_vreg (the closure pointer) in the target's static-chain scratch register
        // (R10 on x86-64, X10 on AArch64, t3 on RISC-V so we never clobber a0).
        let env_reg = self.closure_env_reg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(env_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(callee_vreg)),
        });

        self.emit(MachineInstruction::Call {
            target: MachineOperand::Register(MachineRegister::Virtual(code_ptr_reg)),
            num_args: args.len(),
        });

        if total > 0 {
            self.emit(MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Physical(stack_base)),
                src: MachineOperand::Immediate(total as i64),
            });
        }
    }

    fn remap_operand(&self, op: &mut MachineOperand) {
        let ret_phys = self.return_reg();
        let fp_ret_phys = self.fp_return_reg();
        match op {
            MachineOperand::Register(MachineRegister::Physical(p)) => {
                if *p == PhysicalRegister(0) && ret_phys != PhysicalRegister(0) {
                    *p = ret_phys;
                } else if *p == PhysicalRegister::xmm(0) && fp_ret_phys != PhysicalRegister::xmm(0)
                {
                    *p = fp_ret_phys;
                }
            }
            MachineOperand::Memory { base, .. } => {
                if let MachineRegister::Physical(p) = base {
                    if *p == PhysicalRegister(0) && ret_phys != PhysicalRegister(0) {
                        *p = ret_phys;
                    } else if *p == PhysicalRegister::xmm(0)
                        && fp_ret_phys != PhysicalRegister::xmm(0)
                    {
                        *p = fp_ret_phys;
                    }
                }
            }
            _ => {}
        }
    }

    fn remap_instruction(&self, inst: &mut MachineInstruction) {
        match inst {
            MachineInstruction::Move { dst, src }
            | MachineInstruction::Load { dst, src, .. }
            | MachineInstruction::Store { dst, src, .. }
            | MachineInstruction::Add { dst, src }
            | MachineInstruction::Sub { dst, src }
            | MachineInstruction::Mul { dst, src }
            | MachineInstruction::Div { dst, src }
            | MachineInstruction::UDiv { dst, src }
            | MachineInstruction::Mod { dst, src }
            | MachineInstruction::UMod { dst, src }
            | MachineInstruction::And { dst, src }
            | MachineInstruction::Or { dst, src }
            | MachineInstruction::Xor { dst, src }
            | MachineInstruction::Shl { dst, src }
            | MachineInstruction::Shr { dst, src }
            | MachineInstruction::Sar { dst, src }
            | MachineInstruction::Compare { lhs: dst, rhs: src }
            | MachineInstruction::Test { lhs: dst, rhs: src }
            | MachineInstruction::FAdd { dst, src, .. }
            | MachineInstruction::FSub { dst, src, .. }
            | MachineInstruction::FMul { dst, src, .. }
            | MachineInstruction::FDiv { dst, src, .. } => {
                self.remap_operand(dst);
                self.remap_operand(src);
            }
            MachineInstruction::Neg { dst }
            | MachineInstruction::Not { dst }
            | MachineInstruction::SetCc { dst, .. }
            | MachineInstruction::Pop { dst }
            | MachineInstruction::FNeg { dst, .. } => {
                self.remap_operand(dst);
            }
            MachineInstruction::Push { src } | MachineInstruction::Call { target: src, .. } => {
                self.remap_operand(src);
            }
            MachineInstruction::Custom { operands, .. } => {
                for op in operands {
                    self.remap_operand(op);
                }
            }
            _ => {}
        }
    }

    pub fn emit(&mut self, mut inst: MachineInstruction) {
        self.remap_instruction(&mut inst);
        if let MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(_)),
            src: MachineOperand::Register(MachineRegister::Physical(src)),
        } = &inst
            && *src == self.frame_pointer_reg()
        {
            // A register now addresses this frame; see the inliner.
            self.func.frame_address_taken = true;
        }
        if let Some(block) = self
            .func
            .blocks
            .iter_mut()
            .find(|b| b.id == self.current_block_id)
        {
            if let Some(last) = block.instructions.last() {
                if matches!(
                    last,
                    MachineInstruction::Return | MachineInstruction::Branch { .. }
                ) {
                    return;
                }
            }
            block.push(inst);
        }
    }

    pub(super) fn block_is_terminated(&self) -> bool {
        self.func
            .blocks
            .iter()
            .find(|b| b.id == self.current_block_id)
            .and_then(|b| b.instructions.last())
            .is_some_and(|last| {
                matches!(
                    last,
                    MachineInstruction::Return | MachineInstruction::Branch { .. }
                )
            })
    }

    /// Convert any expression into a runtime handle (for composite values or typed runtime storage).
    pub fn lower_to_handle(&mut self, expr: &HirExpr) -> VirtualRegister {
        self.lower_to_handle_with_type(expr, None)
    }

    /// Convert an expression into a typed runtime handle if a type hint is present.
    pub fn lower_to_handle_with_type(
        &mut self,
        expr: &HirExpr,
        ty: Option<&HirType>,
    ) -> VirtualRegister {
        if self.is_bigint_expr(expr) {
            return self.lower_expression(expr);
        }
        if let Some(t) = ty {
            match t {
                HirType::I8 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_i8", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::I16 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_i16", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::I32 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_i32", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::Int => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args(self.signed_boxing_fn("aot_make_int"), &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::I64 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args(self.signed_boxing_fn("aot_make_i64"), &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::U8 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_u8", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::U16 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_u16", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::U32 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_u32", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::U64 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_u64", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::F32 => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_box_float_call("aot_make_f32", vreg, true);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::F64 | HirType::Float => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_box_float_call("aot_make_f64", vreg, false);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::Bool => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_bool", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                HirType::Char => {
                    let vreg = self.lower_expression(expr);
                    let out = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_char", &[vreg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out;
                }
                _ => {}
            }
        }

        let out_handle = self.func.alloc_vreg();
        match expr {
            HirExpr::Literal(lit) => {
                match lit {
                    HirLiteral::String(s) => {
                        let str_idx = self.module.add_string(s);
                        let sym_name = format!("__str_{}", str_idx);
                        let str_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                            src: MachineOperand::Symbol(sym_name),
                        });
                        self.emit_call_with_args("aot_make_string", &[str_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::Int(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n),
                        });
                        self.emit_call_with_args(self.signed_boxing_fn("aot_make_int"), &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::U8(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_u8", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::U16(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_u16", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::U32(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_u32", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::U64(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_u64", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::I8(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_i8", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::I16(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_i16", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::I32(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                        self.emit_call_with_args("aot_make_i32", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::I64(n) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*n),
                        });
                        self.emit_call_with_args(self.signed_boxing_fn("aot_make_i64"), &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::Float(f) | HirLiteral::F64(f) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(f.to_bits() as i64),
                        });
                        self.emit_box_float_call("aot_make_f64", arg_reg, false);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::F32(f) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate((*f as f64).to_bits() as i64),
                        });
                        self.emit_box_float_call("aot_make_f32", arg_reg, false);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::Bool(b) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(if *b { 1 } else { 0 }),
                        });
                        self.emit_call_with_args("aot_make_bool", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::Char(c) => {
                        let arg_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(arg_reg)),
                            src: MachineOperand::Immediate(*c as i64),
                        });
                        self.emit_call_with_args("aot_make_char", &[arg_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    HirLiteral::BigInt(bi) => {
                        let reg = self.emit_bigint_literal(bi);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Virtual(reg)),
                        });
                    }
                    HirLiteral::Null => {
                        self.emit_call_with_args("aot_make_null", &[]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    _ => {
                        self.emit_call_with_args("aot_make_null", &[]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                }
                out_handle
            }
            HirExpr::LoadVar(name) => {
                let val_reg = self.lower_expression(expr);
                if let Some(ref ty) = self.var_type(name) {
                    match ty {
                        HirType::I8 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_i8", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::I16 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_i16", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::I32 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_i32", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::Int => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args(
                                self.signed_boxing_fn("aot_make_int"),
                                &[val_reg],
                            );
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::I64 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args(
                                self.signed_boxing_fn("aot_make_i64"),
                                &[val_reg],
                            );
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::U8 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_u8", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::U16 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_u16", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::U32 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_u32", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::U64 => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_u64", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::F32 => {
                            let out = self.func.alloc_vreg();
                            self.emit_box_float_call("aot_make_f32", val_reg, true);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::F64 | HirType::Float => {
                            let out = self.func.alloc_vreg();
                            self.emit_box_float_call("aot_make_f64", val_reg, false);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::Bool => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_bool", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::Char => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_char", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        HirType::String => {
                            let out = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_make_string", &[val_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out;
                        }
                        _ => return val_reg,
                    }
                }
                val_reg
            }
            HirExpr::ObjectLiteral(_)
            | HirExpr::StructLiteral(..)
            | HirExpr::ArrayLiteral(_)
            | HirExpr::TupleLiteral(_)
            | HirExpr::SetLiteral(_)
            | HirExpr::DictLiteral(_) => self.lower_expression(expr),
            // Field loads may return raw unboxed ints (`t.0`); wrap so
            // `assert_eq(t.0, 0)` does not pass a bare 0 into unpack→Null.
            HirExpr::MemberAccess(..) => {
                let value = self.lower_expression(expr);
                self.wrap_vreg_to_handle(expr, value)
            }
            HirExpr::Index(target, _) => {
                if self.is_raw_pointer_expr(target) {
                    return self.lower_expression(expr);
                }
                // Reuse expression lowering (i64_unboxed for int indexes, which
                // returns raw ints/float bits) then box for handle consumers.
                // Direct `aot_get_index_handle` skipped DynArray and left float
                // handle words for `aot_print_f64` to misinterpret.
                let value = self.lower_expression(expr);
                self.wrap_vreg_to_handle(expr, value)
            }
            HirExpr::Call(..) | HirExpr::MethodCall(..) => {
                let value = self.lower_expression(expr);
                self.wrap_vreg_to_handle(expr, value)
            }
            HirExpr::Lambda(..) => {
                let fn_ptr_reg = self.lower_expression(expr);
                let out_handle = self.func.alloc_vreg();
                self.emit_call_with_args("aot_make_function", &[fn_ptr_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_handle)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_handle
            }
            _ => {
                // Unknown shape: lower the value once and wrap it using type
                // inference. Routing known scalar types through the make_*
                // constructors avoids the raw-pointer heuristic (which used
                // to crash on computed ints >= 0x10000, e.g. print(70000 + 5)).
                let val_reg = self.lower_expression(expr);
                self.wrap_vreg_to_handle(expr, val_reg)
            }
        }
    }

    pub fn lower_statement(&mut self, stmt: &HirStmt) {
        match stmt {
            HirStmt::Let {
                name,
                ty,
                init,
                is_borrowed,
                is_atomic,
                ..
            } => {
                if init.as_ref().is_some_and(|e| self.is_bigint_expr(e)) {
                    self.bigint_vars.insert(name.clone());
                } else {
                    self.bigint_vars.remove(name);
                }
                let mut inferred_ty = if let Some(t) = ty {
                    Some(t.clone())
                } else if let Some(HirExpr::Share(inner)) = init {
                    // Untyped `share x = …` still owns an ARC handle.
                    Some(HirType::Shared(Box::new(
                        self.infer_expr_type(inner).unwrap_or(HirType::Any),
                    )))
                } else if let Some(HirExpr::Downgrade(inner)) = init {
                    Some(HirType::Weak(Box::new(
                        self.infer_expr_type(inner).unwrap_or(HirType::Any),
                    )))
                } else if let Some(expr) = init {
                    self.infer_expr_type(expr)
                } else {
                    None
                };
                if let Some(expr) = init
                    && (ty.is_none() || matches!(ty, Some(HirType::Int)))
                {
                    inferred_ty = self.normalize_target_int_type(expr, inferred_ty);
                }
                if self.target.architecture == Architecture::X86
                    && FunctionLoweringContext::is_wide_integer_type(inferred_ty.as_ref())
                {
                    self.unsupported("64-bit integer locals on i686");
                }
                if self.target.architecture == Architecture::X86
                    && is_f32_type(inferred_ty.as_ref())
                {
                    self.unsupported(
                        "32-bit float (`f32`) locals on i686 (only `f64` is supported)",
                    );
                }
                if self.target.architecture == Architecture::I8086
                    && FunctionLoweringContext::is_overwide_for_i8086(inferred_ty.as_ref())
                {
                    self.unsupported("64-bit integer locals on 16-bit i8086");
                }
                if self.is_avr()
                    && FunctionLoweringContext::is_wide_integer_type(inferred_ty.as_ref())
                {
                    self.unsupported("64-bit integer locals on 8-bit AVR ATmega328P");
                }
                if self.is_dsp56000()
                    && FunctionLoweringContext::is_wide_integer_type(inferred_ty.as_ref())
                {
                    self.unsupported("64-bit integer locals on 24-bit DSP56000");
                }
                let slot_size = self.local_slot_size(inferred_ty.as_ref());
                let off = if let Some(&(pre_off, _)) = self.coro_live_slots.get(name) {
                    pre_off
                } else {
                    let slot = self.alloc_stack_slot(slot_size);
                    -(slot + slot_size)
                };
                if self.is_owned_handle_type(inferred_ty.as_ref()) {
                    // Pre-zero owned handle slots so partial-initialization throws
                    // or uninitialized exits never drop stack garbage.
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Immediate(0),
                    });
                }
                if let Some(expr) = init {
                    self.current_let_non_escaping = !self.escaping_vars.contains(name)
                        && !self.tracked_scope_stack.is_empty()
                        && self
                            .target
                            .arch_descriptor()
                            .runtime_capabilities
                            .allocation;
                    let set_literal_override;
                    let strong_inner_override;
                    let mut strong_needs_clone = false;
                    let lowered_init = if matches!(ty, Some(HirType::Set(_)))
                        && matches!(expr, HirExpr::ObjectLiteral(entries) if entries.is_empty())
                    {
                        set_literal_override = HirExpr::SetLiteral(Vec::new());
                        &set_literal_override
                    } else if *is_borrowed == Some(false)
                        && let HirExpr::Share(inner) = expr
                    {
                        // `strong x = y`: `y` is already a strong/shared handle
                        // (or a call returning one), never wrap it in a new ARC.
                        strong_inner_override = inner.as_ref();
                        strong_needs_clone = !matches!(strong_inner_override, HirExpr::Call(..));
                        strong_inner_override
                    } else {
                        expr
                    };
                    let vreg = if matches!(
                        ty.as_ref(),
                        Some(HirType::Array(elem, crate::ir::hir::ArrayKind::FixedRaw(_)))
                            if matches!(
                                elem.as_ref(),
                                HirType::Int
                                    | HirType::I64
                                    | HirType::I32
                                    | HirType::I16
                                    | HirType::I8
                                    | HirType::U64
                                    | HirType::U32
                                    | HirType::U16
                                    | HirType::U8
                            )
                    ) && !self.escaping_vars.contains(name)
                        && !self.boxed_vars.contains(name)
                        && !self.captured_vars.contains_key(name)
                        && let HirExpr::ArrayLiteral(elems) = lowered_init
                        && !elems.is_empty()
                        && elems.len() <= 256
                    {
                        let byte_size = (elems.len() as i32) * 8;
                        let buf_slot = self.alloc_stack_slot(byte_size);
                        let base_reg = self.func.alloc_vreg();
                        let fp_reg = self.frame_pointer_reg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(base_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                        });
                        self.emit(MachineInstruction::Sub {
                            dst: MachineOperand::Register(MachineRegister::Virtual(base_reg)),
                            src: MachineOperand::Immediate((buf_slot + byte_size) as i64),
                        });
                        self.func.mark_noalias(base_reg);
                        for (idx, elem_expr) in elems.iter().enumerate() {
                            let val_reg = self.lower_expression(elem_expr);
                            self.emit(MachineInstruction::Store {
                                dst: MachineOperand::Memory {
                                    base: MachineRegister::Virtual(base_reg),
                                    offset: (idx as i32) * 8,
                                    index: None,
                                },
                                src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                                size: 8,
                            });
                        }
                        self.unboxed_raw_arrays.insert(name.clone(), elems.len());
                        base_reg
                    } else {
                        self.lower_expression(lowered_init)
                    };
                    let vreg = if strong_needs_clone {
                        self.emit_call_with_args("adesh_rt_arc_clone", &[vreg]);
                        let cloned = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(cloned)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        cloned
                    } else {
                        vreg
                    };
                    self.current_let_non_escaping = false;
                    let vreg = self.coerce_to_declared_float(ty.as_ref(), expr, vreg);
                    if let Some(declared) = ty {
                        self.emit_int_store_check(expr, vreg, declared);
                    }
                    let src_ty = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
                    let mut vreg =
                        self.widen_to_32_if_needed(vreg, src_ty.as_ref(), inferred_ty.as_ref());
                    if !matches!(expr, HirExpr::Literal(HirLiteral::Null)) {
                        let array_ty = match ty.as_ref() {
                            Some(HirType::Array(elem, kind)) => Some((elem.as_ref(), kind)),
                            _ => None,
                        };
                        if let Some((elem_ty, kind)) = array_ty {
                            use crate::ir::hir::ArrayKind;
                            let type_str = match elem_ty {
                                HirType::I8 => "i8",
                                HirType::I16 => "i16",
                                HirType::I32 => "i32",
                                HirType::I64 | HirType::Int => "i64",
                                HirType::U8 => "u8",
                                HirType::U16 => "u16",
                                HirType::U32 => "u32",
                                HirType::U64 => "u64",
                                HirType::F32 => "f32",
                                HirType::F64 | HirType::Float => "f64",
                                HirType::Bool => "bool",
                                HirType::String => "string",
                                _ => "any",
                            };
                            match kind {
                                ArrayKind::Fixed(n) => {
                                    let type_reg = self
                                        .lower_literal(&HirLiteral::String(type_str.to_string()));
                                    let cap_reg = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            cap_reg,
                                        )),
                                        src: MachineOperand::Immediate(*n as i64),
                                    });
                                    self.emit_call_with_args(
                                        "aot_array_to_fixed",
                                        &[vreg, type_reg, cap_reg],
                                    );
                                    let conv = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            conv,
                                        )),
                                        src: MachineOperand::Register(MachineRegister::Physical(
                                            self.return_reg(),
                                        )),
                                    });
                                    vreg = conv;
                                }
                                ArrayKind::FixedRaw(n) => {
                                    let type_reg = self
                                        .lower_literal(&HirLiteral::String(type_str.to_string()));
                                    let cap_reg = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            cap_reg,
                                        )),
                                        src: MachineOperand::Immediate(*n as i64),
                                    });
                                    self.emit_call_with_args(
                                        "aot_array_to_fixed_raw",
                                        &[vreg, type_reg, cap_reg],
                                    );
                                    let conv = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            conv,
                                        )),
                                        src: MachineOperand::Register(MachineRegister::Physical(
                                            self.return_reg(),
                                        )),
                                    });
                                    vreg = conv;
                                }
                                ArrayKind::Raw => {
                                    let type_reg = self
                                        .lower_literal(&HirLiteral::String(type_str.to_string()));
                                    self.emit_call_with_args("aot_array_to_raw", &[vreg, type_reg]);
                                    let conv = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            conv,
                                        )),
                                        src: MachineOperand::Register(MachineRegister::Physical(
                                            self.return_reg(),
                                        )),
                                    });
                                    vreg = conv;
                                }
                                ArrayKind::Dynamic => {
                                    if type_str != "any" {
                                        let type_reg = self.lower_literal(&HirLiteral::String(
                                            type_str.to_string(),
                                        ));
                                        self.emit_call_with_args(
                                            "aot_array_to_dynamic",
                                            &[vreg, type_reg],
                                        );
                                        self.emit_index_error_check();
                                        let conv = self.func.alloc_vreg();
                                        self.emit(MachineInstruction::Move {
                                            dst: MachineOperand::Register(
                                                MachineRegister::Virtual(conv),
                                            ),
                                            src: MachineOperand::Register(
                                                MachineRegister::Physical(self.return_reg()),
                                            ),
                                        });
                                        vreg = conv;
                                    }
                                }
                            }
                        }
                    }
                    if matches!(inferred_ty, Some(HirType::Shared(_)))
                        && matches!(
                            expr,
                            HirExpr::LoadVar(_)
                                | HirExpr::MemberAccess(_, _)
                                | HirExpr::Index(_, _)
                        )
                    {
                        self.emit_call_with_args("adesh_rt_arc_clone", &[vreg]);
                        let cloned = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(cloned)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        vreg = cloned;
                    } else if matches!(inferred_ty, Some(HirType::Weak(_)))
                        && matches!(
                            expr,
                            HirExpr::LoadVar(_)
                                | HirExpr::MemberAccess(_, _)
                                | HirExpr::Index(_, _)
                        )
                    {
                        self.emit_call_with_args("adesh_rt_weak_clone", &[vreg]);
                        let cloned = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(cloned)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        vreg = cloned;
                    }
                    if let HirExpr::Move(inner) = expr
                        && let HirExpr::LoadVar(src_name) = &**inner
                        && let Some(&(src_slot, ref src_ty)) = self.local_vars.get(src_name)
                        && self.is_owned_handle_type(src_ty.as_ref())
                    {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::StackSlot(src_slot),
                            src: MachineOperand::Immediate(0),
                        });
                    }
                    let store_reg = if self.boxed_vars.contains(name) {
                        // Heap-cell box so nested lambdas/IIFEs share mutation.
                        let payload = self.wrap_vreg_to_handle(expr, vreg);
                        self.emit_make_cell(payload)
                    } else {
                        vreg
                    };
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Register(MachineRegister::Virtual(store_reg)),
                    });
                } else {
                    // Typed `let x: dict;` / `let s: set;` — default to empty
                    // containers (interpreter parity; Class("dict") annotations).
                    let default_expr = match ty.as_ref() {
                        Some(HirType::Dict(_, _) | HirType::Object) => {
                            Some(HirExpr::ObjectLiteral(Vec::new()))
                        }
                        Some(HirType::Set(_)) => Some(HirExpr::SetLiteral(Vec::new())),
                        Some(HirType::Array(_, _)) => Some(HirExpr::ArrayLiteral(Vec::new())),
                        Some(HirType::Class(n))
                            if matches!(
                                n.as_str(),
                                "dict" | "Dict" | "map" | "Map" | "object" | "Object"
                            ) =>
                        {
                            Some(HirExpr::ObjectLiteral(Vec::new()))
                        }
                        Some(HirType::Class(n)) if matches!(n.as_str(), "set" | "Set") => {
                            Some(HirExpr::SetLiteral(Vec::new()))
                        }
                        Some(HirType::Class(n))
                            if matches!(n.as_str(), "array" | "Array" | "list" | "List") =>
                        {
                            Some(HirExpr::ArrayLiteral(Vec::new()))
                        }
                        _ => None,
                    };
                    if let Some(expr) = default_expr {
                        let vreg = self.lower_expression(&expr);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::StackSlot(off),
                            src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                        });
                    }
                }
                if let Some(HirExpr::Spawn(inner)) = init
                    && !self.is_async_spawn_expr(inner)
                {
                    self.thread_handles.insert(name.clone());
                }
                // `let h = thread.spawn(...)` — track for `h.join()`.
                if let Some(HirExpr::MethodCall(target, method, _)) = init
                    && matches!(method.as_str(), "spawn" | "spawn_named")
                    && matches!(
                        target.as_ref(),
                        HirExpr::LoadVar(n)
                            if self
                                .scope
                                .stdlib_aliases
                                .get(n)
                                .is_some_and(|m| *m == NativeStdlibModule::Thread)
                    )
                {
                    self.thread_handles.insert(name.clone());
                }
                if *is_atomic {
                    self.atomic_locals.insert(name.clone());
                }
                self.declare_local(name, off, inferred_ty);
            }
            HirStmt::LetTuple { names, init, .. } => {
                if let Some(expr) = init {
                    if let HirExpr::TupleLiteral(elements) = expr {
                        let mut regs = Vec::new();
                        for elem in elements {
                            let r = self.lower_expression(elem);
                            regs.push((r, self.infer_expr_type(elem)));
                        }
                        for (name, (r, ty)) in names.iter().zip(regs) {
                            let slot = self.alloc_stack_slot(8);
                            let off = -(slot + 8);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(off),
                                src: MachineOperand::Register(MachineRegister::Virtual(r)),
                            });
                            self.declare_local(name, off, ty);
                        }
                    } else {
                        let tuple_elem_tys = match self.infer_expr_type(expr) {
                            Some(HirType::Tuple(tys)) => Some(tys),
                            _ => None,
                        };
                        let tup_handle = self.lower_to_handle(expr);
                        for (i, name) in names.iter().enumerate() {
                            let idx_val_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(
                                    idx_val_reg,
                                )),
                                src: MachineOperand::Immediate(i as i64),
                            });
                            let idx_handle = self.func.alloc_vreg();
                            self.emit_call_with_args(
                                self.signed_boxing_fn("aot_make_i64"),
                                &[idx_val_reg],
                            );
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(idx_handle)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            let elem_reg = self.func.alloc_vreg();
                            self.emit_call_with_args("aot_get_index", &[tup_handle, idx_handle]);
                            self.emit_index_error_check();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            self.emit_call_with_args("aot_unbox", &[elem_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            let slot = self.alloc_stack_slot(8);
                            let off = -(slot + 8);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(off),
                                src: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                            });
                            // `aot_unbox` only unboxes integer/char payloads and leaves
                            // floats/bools/objects as boxed handles, so only propagate
                            // integer/char element types to `local_vars`.
                            let elem_ty = tuple_elem_tys
                                .as_ref()
                                .and_then(|tys| tys.get(i))
                                .filter(|t| {
                                    matches!(
                                        t,
                                        HirType::I8
                                            | HirType::I16
                                            | HirType::I32
                                            | HirType::I64
                                            | HirType::Int
                                            | HirType::U8
                                            | HirType::U16
                                            | HirType::U32
                                            | HirType::U64
                                            | HirType::Char
                                    )
                                })
                                .cloned()
                                .unwrap_or(HirType::Any);
                            self.declare_local(name, off, Some(elem_ty));
                        }
                    }
                }
            }
            HirStmt::Assign { target, value, .. } => match target {
                HirExpr::LoadVar(name) => {
                    let is_thread_spawn = matches!(value, HirExpr::Spawn(_))
                        || matches!(
                            value,
                            HirExpr::MethodCall(t, m, _)
                                if matches!(m.as_str(), "spawn" | "spawn_named")
                                    && matches!(
                                        t.as_ref(),
                                        HirExpr::LoadVar(n)
                                            if self
                                                .scope
                                                .stdlib_aliases
                                                .get(n)
                                                .is_some_and(|m| *m == NativeStdlibModule::Thread)
                                    )
                        );
                    if is_thread_spawn {
                        self.thread_handles.insert(name.clone());
                    } else {
                        self.thread_handles.remove(name);
                    }
                    if self.boxed_vars.contains(name)
                        && (self.local_vars.contains_key(name)
                            || self.captured_vars.contains_key(name))
                    {
                        let cell = self.emit_load_boxed_cell(name);
                        let payload = self.lower_to_handle(value);
                        self.emit_store_cell_payload(cell, payload);
                        let assigned_type = self.infer_expr_type(value);
                        self.refine_null_local_type(name, assigned_type);
                    } else {
                        let val_vreg = self.lower_expression(value);
                        if let Some((slot, var_ty)) = self.local_vars.get(name).cloned() {
                            if let Some(declared) = &var_ty {
                                self.emit_int_store_check(value, val_vreg, declared);
                            }
                            let val_vreg =
                                self.coerce_to_declared_float(var_ty.as_ref(), value, val_vreg);
                            let src_ty =
                                self.normalize_target_int_type(value, self.infer_expr_type(value));
                            let mut val_vreg = self.widen_to_32_if_needed(
                                val_vreg,
                                src_ty.as_ref(),
                                var_ty.as_ref(),
                            );
                            if matches!(var_ty, Some(HirType::Shared(_)))
                                && matches!(
                                    value,
                                    HirExpr::LoadVar(_)
                                        | HirExpr::MemberAccess(_, _)
                                        | HirExpr::Index(_, _)
                                )
                            {
                                self.emit_call_with_args("adesh_rt_arc_clone", &[val_vreg]);
                                let cloned = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(cloned)),
                                    src: MachineOperand::Register(MachineRegister::Physical(
                                        PhysicalRegister(0),
                                    )),
                                });
                                val_vreg = cloned;
                            } else if matches!(var_ty, Some(HirType::Weak(_)))
                                && matches!(
                                    value,
                                    HirExpr::LoadVar(_)
                                        | HirExpr::MemberAccess(_, _)
                                        | HirExpr::Index(_, _)
                                )
                            {
                                self.emit_call_with_args("adesh_rt_weak_clone", &[val_vreg]);
                                let cloned = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(cloned)),
                                    src: MachineOperand::Register(MachineRegister::Physical(
                                        PhysicalRegister(0),
                                    )),
                                });
                                val_vreg = cloned;
                            }
                            if let HirExpr::Move(inner) = value
                                && let HirExpr::LoadVar(src_name) = &**inner
                                && src_name != name
                                && let Some(&(src_slot, ref src_ty)) = self.local_vars.get(src_name)
                                && self.is_owned_handle_type(src_ty.as_ref())
                            {
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::StackSlot(src_slot),
                                    src: MachineOperand::Immediate(0),
                                });
                            }
                            if matches!(var_ty, Some(HirType::Shared(_)) | Some(HirType::Weak(_))) {
                                self.emit_release_local(var_ty.as_ref(), slot);
                            }
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(slot),
                                src: MachineOperand::Register(MachineRegister::Virtual(val_vreg)),
                            });
                            let assigned_type = self.infer_expr_type(value);
                            self.refine_null_local_type(name, assigned_type);
                        } else if let Some(&env_offset) = self.captured_vars.get(name) {
                            let env_ptr_reg = self.func.alloc_vreg();
                            let env_slot =
                                self.closure_env_slot.expect("closure_env_slot must be set");
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(
                                    env_ptr_reg,
                                )),
                                src: MachineOperand::StackSlot(env_slot),
                            });
                            let word_bytes = self.scalar_slot_size() as u8;
                            self.emit(MachineInstruction::Store {
                                dst: MachineOperand::Memory {
                                    base: MachineRegister::Virtual(env_ptr_reg),
                                    offset: env_offset,
                                    index: None,
                                },
                                src: MachineOperand::Register(MachineRegister::Virtual(val_vreg)),
                                size: word_bytes,
                            });
                        } else if let Some((sym, _, is_tls)) = self.global_for(name) {
                            self.emit_global_store(&sym, val_vreg, is_tls);
                        } else {
                            self.check_capture(name);
                            let word_bytes = self.scalar_slot_size();
                            let slot = self.alloc_stack_slot(word_bytes);
                            let off = -(slot + word_bytes);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(off),
                                src: MachineOperand::Register(MachineRegister::Virtual(val_vreg)),
                            });
                            let ty = self.infer_expr_type(value);
                            self.declare_local(name, off, ty);
                        }
                    }
                }
                HirExpr::MemberAccess(obj_expr, field_name) => {
                    let obj_reg = self.lower_expression(obj_expr);
                    let str_idx = self.module.add_string(field_name);
                    let sym_name = format!("__str_{}", str_idx);
                    let str_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                        src: MachineOperand::Symbol(sym_name),
                    });
                    if self.scalar_slot_size() == 8
                        && !self.is_bigint_expr(value)
                        && matches!(self.infer_expr_type(value), Some(HirType::I64))
                    {
                        let raw = self.lower_expression(value);
                        self.emit_call_with_args("aot_set_field_i64", &[obj_reg, str_reg, raw]);
                    } else {
                        let val_handle = self.lower_to_handle(value);
                        self.emit_call_with_args(
                            "aot_set_field_str",
                            &[obj_reg, str_reg, val_handle],
                        );
                    }
                    self.write_back_receiver(obj_expr, obj_reg);
                }
                HirExpr::Index(obj_expr, index_expr) => {
                    let borrowed_inner = match self.infer_expr_type(obj_expr) {
                        Some(HirType::Borrow(inner, _))
                        | Some(HirType::BorrowImmut(inner))
                        | Some(HirType::BorrowMut(inner)) => Some(*inner),
                        _ => None,
                    };
                    let is_raw = self.is_raw_pointer_expr(obj_expr)
                        || matches!(
                            borrowed_inner,
                            Some(HirType::Class(ref name)) if name.starts_with('*')
                        );
                    let mut obj_reg = self.lower_expression(obj_expr);
                    if borrowed_inner.is_some() {
                        let deref_reg = self.func.alloc_vreg();
                        let word_bytes = self.scalar_slot_size() as u8;
                        self.emit(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(deref_reg)),
                            src: MachineOperand::Memory {
                                base: MachineRegister::Virtual(obj_reg),
                                offset: 0,
                                index: None,
                            },
                            size: word_bytes,
                        });
                        obj_reg = deref_reg;
                    }
                    if is_raw {
                        // Raw memory from `alloc()`: `aot_set_index` expects a
                        // runtime *handle* (an index into the runtime value
                        // store), so routing a raw pointer through it writes
                        // through a bogus handle — silent wrong code. Raw
                        // memory is stored to directly, in i64 slots.
                        let idx_reg = self.lower_expression(index_expr);
                        let val_reg = self.lower_expression(value);
                        let idx_reg = self.emit_stack_array_check(obj_expr, idx_reg, true);
                        let addr_reg = self.emit_raw_index_address(obj_reg, idx_reg);
                        let word_bytes = self.scalar_slot_size() as u8;
                        self.emit(MachineInstruction::Store {
                            dst: MachineOperand::Memory {
                                base: MachineRegister::Virtual(addr_reg),
                                offset: 0,
                                index: None,
                            },
                            src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                            size: word_bytes,
                        });
                    } else if !self.scope.enable_native_unwind
                        && matches!(
                            self.infer_expr_type(index_expr),
                            Some(
                                HirType::Int
                                    | HirType::I64
                                    | HirType::I32
                                    | HirType::I16
                                    | HirType::I8
                                    | HirType::U32
                                    | HirType::U16
                                    | HirType::U8
                            )
                        )
                    {
                        let idx_reg = self.lower_expression(index_expr);
                        let val_handle = match self.array_elem_type(obj_expr) {
                            Some(ty) => self.lower_element(value, &ty),
                            None => self.lower_to_handle(value),
                        };
                        self.emit_call_with_args(
                            "aot_set_index_i64",
                            &[obj_reg, idx_reg, val_handle],
                        );
                        self.emit_index_error_check();
                    } else {
                        let index_handle = self.lower_to_handle(index_expr);
                        let val_handle = match self.array_elem_type(obj_expr) {
                            Some(ty) => self.lower_element(value, &ty),
                            None => self.lower_to_handle(value),
                        };
                        self.emit_call_with_args(
                            "aot_set_index",
                            &[obj_reg, index_handle, val_handle],
                        );
                        self.emit_index_error_check();
                    }
                    if !is_raw && borrowed_inner.is_none() {
                        self.write_back_nested(obj_expr, obj_reg);
                    }
                }
                HirExpr::Deref(ptr_expr) => {
                    let ptr_reg = self.lower_expression(ptr_expr);
                    let val_reg = self.lower_expression(value);
                    let word_bytes =
                        if self.has_legalized_32bit() && self.func.vreg_width(val_reg, 2) == 4 {
                            4
                        } else {
                            self.scalar_slot_size() as u8
                        };
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(ptr_reg),
                            offset: 0,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        size: word_bytes,
                    });
                }
                _ => {
                    // Unsupported assignment target (e.g. destructuring
                    // assign). Previously the RHS was evaluated and the
                    // assignment silently dropped.
                    self.unsupported(format!(
                        "assignment to `{}` target",
                        hir_variant_name(target)
                    ));
                    self.emit_abort_with_msg(
                        "panic: unsupported assignment target in native backend",
                    );
                    self.lower_expression(value);
                }
            },
            HirStmt::Expr(expr) => {
                self.lower_expression(expr);
            }
            HirStmt::Return(expr_opt) => {
                if let Some(frame_slot) = self.coro_frame_slot {
                    use crate::backends::native::coroutine::{
                        CORO_OFF_RESULT, CORO_OFF_STATE, CORO_POLL_READY, CORO_STATE_COMPLETED,
                    };
                    let val_reg = if let Some(expr) = expr_opt.as_ref() {
                        self.lower_expression(expr)
                    } else {
                        let z = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(z)),
                            src: MachineOperand::Immediate(0),
                        });
                        z
                    };
                    self.emit_defers_since(0);
                    let ret_var_name = if let Some(HirExpr::LoadVar(name)) = expr_opt.as_ref() {
                        Some(name.as_str())
                    } else {
                        None
                    };
                    self.emit_coro_complete_cleanup(ret_var_name);
                    let frame_ptr = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(frame_ptr)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(frame_ptr),
                            offset: CORO_OFF_RESULT,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        size: 8,
                    });
                    let done_state = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(done_state)),
                        src: MachineOperand::Immediate(CORO_STATE_COMPLETED),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(frame_ptr),
                            offset: CORO_OFF_STATE,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(done_state)),
                        size: 8,
                    });
                    let ret_phys = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                        src: MachineOperand::Immediate(CORO_POLL_READY),
                    });
                    self.emit(MachineInstruction::Return);
                    return;
                }
                if let Some(expr) = expr_opt.as_ref()
                    && self.try_lower_tail_call(expr)
                {
                    return;
                }
                // Evaluate the return expression before cleanup, then retain
                // its value while emitting the deferred statements.
                let return_value = expr_opt.as_ref().map(|expr| self.lower_expression(expr));
                if !self.uses_native_unwind() && !self.try_stack.is_empty() && expr_opt.is_some() {
                    self.emit_try_exception_check();
                }
                self.emit_defers_since(0);
                let ret_var_name = if let Some(HirExpr::LoadVar(name)) = expr_opt.as_ref() {
                    Some(name.as_str())
                } else {
                    None
                };
                self.emit_exit_scopes_down_to_non_destructive(0, ret_var_name);
                if self.func.name == "main" {
                    self.emit_uncaught_exception_exit();
                }
                if let Some(sret_off) = self.sret_slot {
                    let sret_ptr = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(sret_ptr)),
                        src: MachineOperand::StackSlot(sret_off),
                    });
                    if let Some(src_vreg) = return_value {
                        let ret_abi = self.abi_type(self.func_ret_type.as_ref());
                        let bytes = ret_abi.size_in_bytes();
                        let word_size = self.scalar_slot_size() as usize;
                        let words = (bytes + word_size - 1) / word_size;
                        for w in 0..words {
                            let temp_vreg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Load {
                                dst: MachineOperand::Register(MachineRegister::Virtual(temp_vreg)),
                                src: MachineOperand::Memory {
                                    base: MachineRegister::Virtual(src_vreg),
                                    offset: (w * word_size) as i32,
                                    index: None,
                                },
                                size: word_size as u8,
                            });
                            self.emit(MachineInstruction::Store {
                                dst: MachineOperand::Memory {
                                    base: MachineRegister::Virtual(sret_ptr),
                                    offset: (w * word_size) as i32,
                                    index: None,
                                },
                                src: MachineOperand::Register(MachineRegister::Virtual(temp_vreg)),
                                size: word_size as u8,
                            });
                        }
                    }
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                        src: MachineOperand::Register(MachineRegister::Virtual(sret_ptr)),
                    });
                } else if let Some(vreg) = return_value {
                    let is_fp = self.func.vreg_class(vreg) == RegisterClass::Float
                        || is_float_type(self.func_ret_type.as_ref());
                    let boxed_float = if is_fp
                        && (self.is_lambda_body || !is_float_type(self.func_ret_type.as_ref()))
                    {
                        // Indirect closure calls and untyped functions return one
                        // integer word, so floating-point results must travel as
                        // value handles.
                        expr_opt
                            .as_ref()
                            .map(|expr| self.wrap_vreg_to_handle(expr, vreg))
                    } else {
                        None
                    };
                    let ret_phys = if is_fp && boxed_float.is_none() {
                        PhysicalRegister::xmm(0)
                    } else {
                        // The integer return register is ABI-specific: RAX/X0 on
                        // x86-64/AArch64 but a0 (x10) on RISC-V, where physical 0
                        // is the hardwired zero register and would discard the value.
                        self.call_conv.return_registers()[0]
                    };
                    let vreg = if let Some(handle) = boxed_float {
                        handle
                    } else if is_fp && let Some(expr) = expr_opt.as_ref() {
                        self.coerce_argument(expr, vreg, self.func_ret_type.clone().as_ref())
                    } else if !is_fp {
                        let ret_src_ty = expr_opt.as_ref().and_then(|e| {
                            self.normalize_target_int_type(e, self.infer_expr_type(e))
                        });
                        self.widen_to_32_if_needed(
                            vreg,
                            ret_src_ty.as_ref(),
                            self.func_ret_type.clone().as_ref(),
                        )
                    } else {
                        vreg
                    };
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                        src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                    });
                }
                self.emit(MachineInstruction::Return);
            }
            HirStmt::Throw(expr) => {
                let handle = self.lower_to_handle(expr);
                self.emit_throw(handle, self.in_catch_depth > 0);
            }
            HirStmt::Defer(stmt) => {
                let id = self.next_defer_id;
                self.next_defer_id += 1;
                self.defer_stack.push(*stmt.clone());
                self.defer_ids.push(id);
            }
            HirStmt::Region { name, .. } => {
                // Lowering only the body would silently drop the arena's
                // bulk free at region exit.
                self.unsupported(format!(
                    "`region {}` blocks (arena bulk-free semantics are not implemented)",
                    name
                ));
            }
            HirStmt::Unsafe(body) => {
                self.lower_statement(body);
            }
            HirStmt::ClassDef(cls) => {
                if let Some(parent) = &cls.extends {
                    let name_reg = self.lower_literal(&HirLiteral::String(cls.name.clone()));
                    let parent_reg = self.lower_literal(&HirLiteral::String(parent.clone()));
                    self.emit_call_with_args("aot_register_class", &[name_reg, parent_reg]);
                }
                for m in &cls.methods {
                    let mut params = vec![(
                        "this".to_string(),
                        Some(HirType::Instance(cls.name.clone())),
                        None,
                    )];
                    params.extend(m.params.iter().map(|(n, t)| (n.clone(), t.clone(), None)));
                    let func = HirFunction {
                        name: format!("{}_{}", cls.name, m.name),
                        params,
                        body: m.body.clone(),
                        ret_type: m.ret_type.clone(),
                        is_async: m.is_async,
                        decorators: Vec::new(),
                        is_exported: true,
                        move_params: Vec::new(),
                        is_test: false,
                        test_ignore: false,
                        test_expect_fail: false,
                        test_timeout: None,
                        is_unsafe: m.is_unsafe,
                    };
                    self.lower_nested_function(&func);
                }
                for m in &cls.static_methods {
                    let func = HirFunction {
                        name: format!("{}_{}", cls.name, m.name),
                        params: m
                            .params
                            .iter()
                            .map(|(n, t)| (n.clone(), t.clone(), None))
                            .collect(),
                        body: m.body.clone(),
                        ret_type: m.ret_type.clone(),
                        is_async: m.is_async,
                        decorators: Vec::new(),
                        is_exported: true,
                        move_params: Vec::new(),
                        is_test: false,
                        test_ignore: false,
                        test_expect_fail: false,
                        test_timeout: None,
                        is_unsafe: m.is_unsafe,
                    };
                    self.lower_nested_function(&func);
                }
                if cls.methods.iter().any(|m| m.name == "drop") {
                    let name_reg = self.lower_literal(&HirLiteral::String(cls.name.clone()));
                    let drop_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(drop_reg)),
                        src: MachineOperand::Symbol(format!("{}_drop", cls.name)),
                    });
                    self.emit_call_with_args("aot_register_class_drop", &[name_reg, drop_reg]);
                }
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_vreg = self.lower_expression(cond);
                let else_lbl = self.fresh_label("else_branch");
                let end_lbl = self.fresh_label("end_if");

                // Test condition != 0 (float-safe: FCmp for FP values)
                self.emit_truthiness_test(cond, cond_vreg);

                if else_branch.is_some() {
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Equal,
                        target: else_lbl.clone(),
                    });
                } else {
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Equal,
                        target: end_lbl.clone(),
                    });
                }

                // Then branch (scope single-statement defer if not a Block)
                let then_defer_mark = self.defer_stack.len();
                self.lower_statement(then_branch);
                if !self.block_is_terminated() {
                    self.run_defers_down_to(then_defer_mark);
                } else {
                    // Return/throw already emitted cleanup; drop then-local
                    // defers so the join / else arm does not inherit them.
                    self.discard_defers_down_to(then_defer_mark);
                }

                if let Some(else_b) = else_branch {
                    // Skip if then already terminated (e.g. `return`); emitting
                    // another Branch into a sealed block is ignored and used to
                    // leave `end_if` without a predecessor from else-only paths.
                    if !self.block_is_terminated() {
                        self.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });
                    }

                    // Start else block
                    let else_id = self.func.create_block(&else_lbl);
                    self.current_block_id = else_id;
                    let else_defer_mark = self.defer_stack.len();
                    self.lower_statement(else_b);
                    if !self.block_is_terminated() {
                        self.run_defers_down_to(else_defer_mark);
                    } else {
                        self.discard_defers_down_to(else_defer_mark);
                    }
                    // Nested if/else as the last stmt in `else` leaves current
                    // on the nested `end_if`. Always jump to the outer join so
                    // `while` bodies continue after `if (c) { return } else { if … }`.
                    if !self.block_is_terminated() {
                        self.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });
                    }
                }

                // Start end block
                let end_id = self.func.create_block(&end_lbl);
                self.current_block_id = end_id;
            }
            HirStmt::While { cond, body } => {
                if !self.is_avr()
                    && !self.is_dsp56000()
                    && crate::backends::native::reg_loop_opt::try_emit_reg_promoted_while(
                        self, cond, body,
                    )
                {
                    return;
                }
                let loop_start_lbl = self.fresh_label("while_start");
                let loop_end_lbl = self.fresh_label("while_end");

                self.loop_stack.push(LoopContext {
                    start_label: loop_start_lbl.clone(),
                    step_label: loop_start_lbl.clone(),
                    end_label: loop_end_lbl.clone(),
                    idx_slot: None,
                    defer_mark: self.defer_stack.len(),
                    tracked_scope_mark: self.tracked_scope_stack.len(),
                });

                self.emit(MachineInstruction::Branch {
                    target: loop_start_lbl.clone(),
                });

                let loop_id = self.func.create_block(&loop_start_lbl);
                self.current_block_id = loop_id;

                let cond_vreg = self.lower_expression(cond);
                // Float-safe truthiness test (FCmp for FP values)
                self.emit_truthiness_test(cond, cond_vreg);
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::Equal,
                    target: loop_end_lbl.clone(),
                });

                let body_defer_mark = self.defer_stack.len();
                self.lower_statement(body);
                self.run_defers_down_to(body_defer_mark);
                self.emit(MachineInstruction::Branch {
                    target: loop_start_lbl,
                });

                let end_id = self.func.create_block(&loop_end_lbl);
                self.current_block_id = end_id;

                self.loop_stack.pop();
            }
            HirStmt::ForIn { var, iter, body } => {
                if let HirExpr::Range(start, end, inclusive) = iter {
                    if !self.is_avr()
                        && !self.is_dsp56000()
                        && self.try_lower_for_range(var, start, end, *inclusive, body)
                    {
                        return;
                    }
                }
                let raw_iter_handle = self.lower_to_handle(iter);
                let iter_handle = self.func.alloc_vreg();
                self.emit_call_with_args("aot_iter_items", &[raw_iter_handle]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(iter_handle)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                let iter_slot = self.alloc_stack_slot(8);
                let iter_off = -(iter_slot + 8);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(iter_off),
                    src: MachineOperand::Register(MachineRegister::Virtual(iter_handle)),
                });

                let len_reg = self.func.alloc_vreg();
                self.emit_call_with_args("aot_len", &[iter_handle]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(len_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                let len_slot = self.alloc_stack_slot(8);
                let len_off = -(len_slot + 8);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(len_off),
                    src: MachineOperand::Register(MachineRegister::Virtual(len_reg)),
                });

                let idx_slot = self.alloc_stack_slot(8);
                let idx_off = -(idx_slot + 8);
                let zero_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                    src: MachineOperand::Immediate(0),
                });
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(idx_off),
                    src: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                });

                let start_lbl = self.fresh_label("for_start");
                let step_lbl = self.fresh_label("for_step");
                let end_lbl = self.fresh_label("for_end");

                self.loop_stack.push(LoopContext {
                    start_label: start_lbl.clone(),
                    step_label: step_lbl.clone(),
                    end_label: end_lbl.clone(),
                    idx_slot: Some(idx_off),
                    defer_mark: self.defer_stack.len(),
                    tracked_scope_mark: self.tracked_scope_stack.len(),
                });

                self.emit(MachineInstruction::Branch {
                    target: start_lbl.clone(),
                });

                let start_id = self.func.create_block(&start_lbl);
                self.current_block_id = start_id;

                let cur_idx_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(cur_idx_reg)),
                    src: MachineOperand::StackSlot(idx_off),
                });
                let cur_len_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(cur_len_reg)),
                    src: MachineOperand::StackSlot(len_off),
                });
                self.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(cur_idx_reg)),
                    rhs: MachineOperand::Register(MachineRegister::Virtual(cur_len_reg)),
                });
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::GreaterOrEqual,
                    target: end_lbl.clone(),
                });

                let cur_iter_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(cur_iter_reg)),
                    src: MachineOperand::StackSlot(iter_off),
                });

                let elem_reg = self.func.alloc_vreg();
                self.emit_call_with_args("aot_get_index", &[cur_iter_reg, cur_idx_reg]);
                self.emit_index_error_check();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit_call_with_args("aot_unbox", &[elem_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });

                let elem_ty = match self.infer_expr_type(iter) {
                    Some(HirType::Array(elem, _)) if *elem != HirType::Any => Some(*elem),
                    _ => None,
                };
                let slot = if let Some(&(s, _)) = self.local_vars.get(var) {
                    s
                } else {
                    let s = self.alloc_stack_slot(8);
                    let off = -(s + 8);
                    self.declare_local(var, off, elem_ty);
                    off
                };
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(slot),
                    src: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                });

                let body_defer_mark = self.defer_stack.len();
                self.lower_statement(body);
                self.run_defers_down_to(body_defer_mark);

                self.emit(MachineInstruction::Branch {
                    target: step_lbl.clone(),
                });

                let step_id = self.func.create_block(&step_lbl);
                self.current_block_id = step_id;
                let inc_idx_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(inc_idx_reg)),
                    src: MachineOperand::StackSlot(idx_off),
                });
                self.emit(MachineInstruction::Add {
                    dst: MachineOperand::Register(MachineRegister::Virtual(inc_idx_reg)),
                    src: MachineOperand::Immediate(1),
                });
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(idx_off),
                    src: MachineOperand::Register(MachineRegister::Virtual(inc_idx_reg)),
                });
                self.emit(MachineInstruction::Branch { target: start_lbl });

                let end_id = self.func.create_block(&end_lbl);
                self.current_block_id = end_id;

                self.loop_stack.pop();
            }
            HirStmt::Break => {
                if let Some(ctx) = self.loop_stack.last() {
                    let end_label = ctx.end_label.clone();
                    let defer_mark = ctx.defer_mark;
                    let tracked_mark = ctx.tracked_scope_mark;
                    // Emit defers registered inside the loop body before
                    // branching out, but preserve the stack for sibling paths.
                    self.emit_defers_since(defer_mark);
                    self.abandon_tracked_scopes_down_to(tracked_mark);
                    self.emit(MachineInstruction::Branch { target: end_label });
                } else {
                    self.emit_abort_with_msg("panic: break outside of a loop");
                }
            }
            HirStmt::Continue => {
                if let Some(ctx) = self.loop_stack.last() {
                    let step_label = ctx.step_label.clone();
                    let defer_mark = ctx.defer_mark;
                    let tracked_mark = ctx.tracked_scope_mark;
                    self.emit_defers_since(defer_mark);
                    self.abandon_tracked_scopes_down_to(tracked_mark);
                    self.emit(MachineInstruction::Branch { target: step_label });
                } else {
                    self.emit_abort_with_msg("panic: continue outside of a loop");
                }
            }
            HirStmt::Jump(expr) => {
                if let Some(ctx) = self.loop_stack.last().cloned() {
                    let target_idx_reg = self.lower_expression(expr);
                    if let Some(idx_slot) = ctx.idx_slot {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::StackSlot(idx_slot),
                            src: MachineOperand::Register(MachineRegister::Virtual(target_idx_reg)),
                        });
                        self.emit(MachineInstruction::Branch {
                            target: ctx.start_label,
                        });
                    } else {
                        self.emit(MachineInstruction::Branch {
                            target: ctx.step_label,
                        });
                    }
                }
            }
            HirStmt::Block(stmts) => {
                // Blocks are defer + variable scopes: defers registered inside
                // run at block exit (innermost first), and inner `let`s stop
                // shadowing outer variables once the block ends.
                let defer_mark = self.defer_stack.len();
                self.push_var_scope();
                let in_try = !self.try_stack.is_empty();
                for s in stmts.iter() {
                    self.lower_statement(s);
                    // Inside a `try` body, check after every statement — including
                    // the last one — so a throwing callee as the final try stmt
                    // still runs try-scoped defers before catch (NJIT parity).
                    // Skip when the statement already terminated (throw/return):
                    // a follow-up check would re-emit drained or still-pending defers.
                    if in_try
                        && self.emitting_defers == 0
                        && !self.block_is_terminated()
                        && !matches!(
                            s,
                            HirStmt::Return(_)
                                | HirStmt::Break
                                | HirStmt::Continue
                                | HirStmt::Throw(_)
                                | HirStmt::Defer(_)
                        )
                    {
                        self.emit_try_exception_check();
                    }
                }
                if !self.block_is_terminated() {
                    self.run_defers_down_to(defer_mark);
                } else {
                    // Terminating stmt already emitted block-scoped defers;
                    // discard so enclosing scopes do not see them twice.
                    self.discard_defers_down_to(defer_mark);
                }
                self.pop_var_scope();
            }
            HirStmt::TryCatch {
                try_block,
                error_name,
                catch_block,
            } => {
                let catch_coop_lbl = self.fresh_label("catch_coop");
                let catch_body_lbl = self.fresh_label("catch_body");
                let end_lbl = self.fresh_label("try_end");
                let catch_err_slot = -(self.alloc_stack_slot(8) + 8);

                let defer_mark = self.defer_stack.len();
                let scope_mark = self.var_scopes.len();
                let tracked_mark = self.tracked_scope_stack.len();
                self.try_stack.push(TryContext {
                    catch_coop_label: catch_coop_lbl.clone(),
                    catch_body_label: catch_body_lbl.clone(),
                    catch_err_slot,
                    defer_mark,
                    scope_mark,
                    tracked_mark,
                });
                self.lower_statement(try_block);
                self.try_stack.pop();
                self.run_defers_down_to(defer_mark);

                self.emit_call_with_args("aot_has_exception", &[]);
                let flag_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
                    rhs: MachineOperand::Immediate(0),
                });
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::NotEqual,
                    target: catch_coop_lbl.clone(),
                });
                self.emit(MachineInstruction::Branch {
                    target: end_lbl.clone(),
                });

                let coop_id = self.func.create_block(&catch_coop_lbl);
                self.current_block_id = coop_id;
                // Taking the exception also clears the pending flag.
                self.emit_call_with_args("aot_get_exception", &[]);
                self.emit_store_unboxed_exception_payload(catch_err_slot);
                self.emit(MachineInstruction::Branch {
                    target: catch_body_lbl.clone(),
                });

                let catch_id = self.func.create_block(&catch_body_lbl);
                self.current_block_id = catch_id;
                self.in_catch_depth += 1;
                self.push_var_scope();
                self.declare_local(error_name, catch_err_slot, Some(HirType::Any));
                self.lower_statement(catch_block);
                self.pop_var_scope();
                self.in_catch_depth -= 1;

                let end_id = self.func.create_block(&end_lbl);
                self.current_block_id = end_id;
            }
            HirStmt::Extend {
                target,
                implements,
                methods,
            } => {
                let clean_t = clean_type_name(target).to_string();
                for iface in implements {
                    let t_reg = self.lower_literal(&HirLiteral::String(clean_t.clone()));
                    let i_reg = self.lower_literal(&HirLiteral::String(iface.clone()));
                    self.emit_call_with_args("aot_register_interface", &[t_reg, i_reg]);
                }
                for m in methods {
                    let func = extend_method_function(target, m);
                    self.lower_nested_function(&func);
                }
            }
            HirStmt::FunctionDef {
                name,
                params,
                body,
                ret_type,
                is_async,
                decorators,
                move_params,
                is_unsafe,
            } => {
                let func = HirFunction {
                    name: name.clone(),
                    params: params.clone(),
                    body: body.clone(),
                    ret_type: ret_type.clone(),
                    is_async: *is_async,
                    decorators: decorators.clone(),
                    is_exported: true,
                    move_params: move_params.clone(),
                    is_test: false,
                    test_ignore: false,
                    test_expect_fail: false,
                    test_timeout: None,
                    is_unsafe: *is_unsafe,
                };
                self.lower_nested_function(&func);
            }
            HirStmt::Import { path, .. }
            | HirStmt::ImportDefault { path, .. }
            | HirStmt::ImportNames { path, .. } => {
                // Resolve virtual native stdlib modules (e.g. `import Collections;`)
                // so that subsequent `Collections.VecDeque()` calls can be lowered.
                if let Ok(Some(stdlib_mod)) = classify_stdlib_module(path) {
                    if let Some(scope) = Rc::get_mut(&mut self.scope) {
                        scope.stdlib_aliases.insert(path.to_string(), stdlib_mod);
                    }
                } else {
                    self.unsupported(format!(
                        "import of \"{}\" (module file could not be resolved)",
                        path
                    ));
                }
            }
        }
    }

    /// Lower a provably ABI-compatible direct local call in return position
    /// as a tail transfer. This path only accepts integer/pointer scalar
    /// arguments, an identical integer/pointer return type, no sret, and no
    /// pending cleanup scopes. Other forms use the ordinary call sequence.
    fn try_lower_tail_call(&mut self, expr: &HirExpr) -> bool {
        if self.target.architecture == Architecture::I8086 || self.is_avr() {
            return false;
        }
        let HirExpr::Call(callee, args, _) = expr else {
            return false;
        };
        let HirExpr::LoadVar(target) = &**callee else {
            return false;
        };
        if target == &self.func.name
            || args.len() > 4
            || self.sret_slot.is_some()
            || !self.defer_stack.is_empty()
            || !self.try_stack.is_empty()
            || self.closure_env_slot.is_some()
            || !self.module.functions.iter().any(|f| f.name == *target)
        {
            return false;
        }
        let Some((param_types, return_type)) = self.fn_signatures.get(target) else {
            return false;
        };
        if param_types.len() != args.len() || return_type != &self.func_ret_type {
            return false;
        }
        if !matches!(
            hir_type_to_abi_type(return_type.as_ref()),
            AbiType::Integer { .. } | AbiType::Pointer
        ) {
            return false;
        }

        for (arg, param_ty) in args.iter().zip(param_types) {
            let Some(arg_ty) = self.infer_expr_type(arg) else {
                return false;
            };
            if &arg_ty != param_ty {
                return false;
            }
            let abi_ty = hir_type_to_abi_type(Some(param_ty));
            if !matches!(abi_ty, AbiType::Integer { .. } | AbiType::Pointer) {
                return false;
            }
        }

        let mut typed_args = Vec::with_capacity(args.len());
        for arg in args {
            let value = self.lower_expression(arg);
            typed_args.push((value, RegisterClass::Gpr));
        }

        let stack_base = self.stack_pointer_reg();
        let (moves, _) = resolve_call_arguments(self.call_conv.as_ref(), &typed_args, stack_base)
            .expect("scalar tail-call argument classification is infallible");
        for inst in moves {
            self.emit(inst);
        }
        self.emit(MachineInstruction::Custom {
            name: "tail_jmp".to_string(),
            operands: vec![MachineOperand::Symbol(target.clone())],
        });
        true
    }

    pub fn lower_expression(&mut self, expr: &HirExpr) -> VirtualRegister {
        let wide_ty = if self.has_legalized_32bit() {
            self.normalize_target_int_type(expr, self.infer_expr_type(expr))
        } else {
            None
        };
        let out_reg = self.lower_expression_inner(expr);
        if self.call_may_throw(expr) {
            self.emit_callee_exception_check();
        }
        if self.has_legalized_32bit() && matches!(wide_ty, Some(HirType::I32 | HirType::U32)) {
            self.func.set_vreg_width(out_reg, 4);
        }
        out_reg
    }

    fn lower_expression_inner(&mut self, expr: &HirExpr) -> VirtualRegister {
        if self.target.architecture == Architecture::X86 {
            let ty = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
            if FunctionLoweringContext::is_wide_integer_type(ty.as_ref()) {
                self.unsupported("64-bit integer operations and values on i686");
            }
        } else if self.target.architecture == Architecture::I8086 {
            let ty = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
            if FunctionLoweringContext::is_overwide_for_i8086(ty.as_ref()) {
                self.unsupported("64-bit integer operations and values on 16-bit i8086");
            }
            if is_float_type(ty.as_ref()) {
                self.unsupported("floating-point operations on 16-bit i8086 (no 8087 FPU)");
            }
        } else if self.is_avr() {
            let ty = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
            if FunctionLoweringContext::is_wide_integer_type(ty.as_ref()) {
                self.unsupported("64-bit integer operations and values on 8-bit AVR ATmega328P");
            }
            if is_float_type(ty.as_ref()) {
                self.unsupported(
                    "floating-point operations on 8-bit AVR ATmega328P (no hardware FPU)",
                );
            }
        } else if self.is_dsp56000() {
            let ty = self.normalize_target_int_type(expr, self.infer_expr_type(expr));
            if FunctionLoweringContext::is_wide_integer_type(ty.as_ref()) {
                self.unsupported("64-bit integer operations and values on 24-bit DSP56000");
            }
            if is_float_type(ty.as_ref()) {
                self.unsupported(
                    "floating-point operations on 24-bit fixed-point DSP56000 (no hardware FPU)",
                );
            }
        }
        match expr {
            HirExpr::Literal(lit) => {
                match lit {
                    HirLiteral::Float(f) | HirLiteral::F64(f) => {
                        if !self.target.arch_descriptor().hardware_float {
                            self.unsupported(
                                "floating-point literals on target without hardware FPU",
                            );
                        }
                        let out_reg = self.func.alloc_fp_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::FloatImmediate(*f),
                        });
                        return out_reg;
                    }
                    HirLiteral::F32(f) => {
                        if self.target.architecture == Architecture::X86 {
                            self.unsupported(
                                "f32 values on i686 (only binary64 x87 is implemented)",
                            );
                        }
                        if !self.target.arch_descriptor().hardware_float {
                            self.unsupported("f32 literals on target without hardware FPU");
                        }
                        let out_reg = self.func.alloc_fp_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(f.to_bits() as u32 as i64),
                        });
                        return out_reg;
                    }
                    _ => {}
                }
                let out_reg = self.func.alloc_vreg();
                match lit {
                    HirLiteral::Int(n) => {
                        if self.target.architecture == Architecture::I8086 {
                            if !(i32::MIN as i64..=u32::MAX as i64).contains(n) {
                                self.unsupported(
                                    "integer literal outside 32-bit range on 16-bit i8086",
                                );
                            }
                            if !(i16::MIN as i64..=u16::MAX as i64).contains(n) {
                                self.func.set_vreg_width(out_reg, 4);
                            }
                        }
                        if self.is_avr() {
                            if !(i32::MIN as i64..=u32::MAX as i64).contains(n) {
                                self.unsupported(
                                    "integer literal outside 32-bit range on 8-bit AVR",
                                );
                            }
                            if !(i16::MIN as i64..=u16::MAX as i64).contains(n) {
                                self.func.set_vreg_width(out_reg, 4);
                            }
                        }
                        if self.is_dsp56000() {
                            if !(i32::MIN as i64..=u32::MAX as i64).contains(n) {
                                self.unsupported(
                                    "integer literal outside 32-bit range on 24-bit DSP56000",
                                );
                            }
                            if !(-(1 << 23)..=(1 << 24) - 1).contains(n) {
                                self.func.set_vreg_width(out_reg, 4);
                            }
                        }
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n),
                        });
                    }
                    HirLiteral::I8(n) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::I16(n) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::I32(n) => {
                        if self.has_legalized_32bit() {
                            self.func.set_vreg_width(out_reg, 4);
                        }
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::I64(n) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n),
                        });
                    }
                    HirLiteral::U8(n) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::U16(n) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::U32(n) => {
                        if self.has_legalized_32bit() {
                            self.func.set_vreg_width(out_reg, 4);
                        }
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::U64(n) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*n as i64),
                        });
                    }
                    HirLiteral::I128(n) => {
                        let lo = (*n as u128) as i64;
                        let hi = ((*n as u128) >> 64) as i64;
                        let hi_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(lo),
                        });
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(hi_reg)),
                            src: MachineOperand::Immediate(hi),
                        });
                        self.i128_pairs.insert(out_reg, hi_reg);
                    }
                    HirLiteral::U128(n) => {
                        let lo = *n as i64;
                        let hi = (*n >> 64) as i64;
                        let hi_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(lo),
                        });
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(hi_reg)),
                            src: MachineOperand::Immediate(hi),
                        });
                        self.i128_pairs.insert(out_reg, hi_reg);
                    }
                    HirLiteral::Bool(b) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(if *b { 1 } else { 0 }),
                        });
                    }
                    HirLiteral::String(s) => {
                        let str_idx = self.module.add_string(s);
                        let sym_name = format!("__str_{}", str_idx);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Symbol(sym_name),
                        });
                    }
                    HirLiteral::Char(c) => {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(*c as i64),
                        });
                    }
                    HirLiteral::BigInt(bi) => {
                        let reg = self.emit_bigint_literal(bi);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(reg)),
                        });
                    }
                    HirLiteral::Null => {
                        // Must be a tagged Null handle (`aot_make_null`), not
                        // raw 0 — otherwise `cur == null` fails when `cur` is a
                        // real Null from HashMap.get and `null` wraps to Int(0).
                        self.emit_call_with_args("aot_make_null", &[]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    other => {
                        self.unsupported(format!(
                            "unsupported literal `{other:?}` in native backend"
                        ));
                    }
                }
                out_reg
            }
            HirExpr::LoadVar(name) => {
                // Parser may emit Variable("super") / Variable("this") instead of
                // HirExpr::{Super,This}; treat both as the method receiver.
                if name == "this" || name == "super" {
                    let out_reg = self.func.alloc_vreg();
                    if let Some((slot, _)) = self.local_vars.get("this").cloned() {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::StackSlot(slot),
                        });
                    } else {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                    }
                    return out_reg;
                }
                if let Some((sym, ty, is_tls)) = self.global_for(name) {
                    return self.emit_global_load(&sym, is_float_type(ty.as_ref()), is_tls);
                }
                if self.boxed_vars.contains(name)
                    && (self.local_vars.contains_key(name) || self.captured_vars.contains_key(name))
                {
                    let cell = self.emit_load_boxed_cell(name);
                    return self.emit_unbox_cell_payload(cell);
                }
                let is_fp = if let Some(&(_, Some(ref ty))) = self.local_vars.get(name) {
                    is_float_type(Some(ty))
                } else if self.captured_vars.contains_key(name) {
                    is_float_type(self.captured_var_types.get(name))
                } else {
                    false
                };
                let out_reg = if is_fp {
                    self.func.alloc_fp_vreg()
                } else {
                    self.func.alloc_vreg()
                };
                if let Some((slot, local_ty)) = self.local_vars.get(name).cloned() {
                    if self.has_legalized_32bit()
                        && matches!(local_ty, Some(HirType::I32 | HirType::U32))
                    {
                        self.func.set_vreg_width(out_reg, 4);
                    }
                    if matches!(
                        local_ty,
                        Some(HirType::Borrow(_, true)) | Some(HirType::BorrowMut(_))
                    ) {
                        self.func.mark_noalias(out_reg);
                    }
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::StackSlot(slot),
                    });
                } else if let Some(&env_off) = self.captured_vars.get(name) {
                    let env_ptr_reg = self.func.alloc_vreg();
                    let env_slot = self.closure_env_slot.expect("closure_env_slot must be set");
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(env_ptr_reg)),
                        src: MachineOperand::StackSlot(env_slot),
                    });
                    let word_bytes = self.scalar_slot_size() as u8;
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(env_ptr_reg),
                            offset: env_off,
                            index: None,
                        },
                        size: word_bytes,
                    });
                } else if self.variant_tags.contains_key(name) {
                    return self.emit_construct_enum(name, None);
                } else if self.check_capture(name) {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                } else if self.module.functions.iter().any(|f| f.name == *name) {
                    // Function referenced as a value: allocate 16-byte closure [fn_ptr, 0]
                    let non_esc = std::mem::take(&mut self.current_let_non_escaping);
                    let use_tracked_rt = self
                        .target
                        .arch_descriptor()
                        .runtime_capabilities
                        .allocation;
                    let size_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(size_reg)),
                        src: MachineOperand::Immediate(16),
                    });
                    if use_tracked_rt {
                        let alloc_sym = if non_esc {
                            "adesh_rt_alloc_scoped_closure"
                        } else {
                            "adesh_rt_alloc_closure"
                        };
                        self.emit_call_with_args(alloc_sym, &[size_reg]);
                    } else {
                        self.emit_call_with_args("aot_alloc", &[size_reg]);
                    }
                    let closure_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(closure_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    let fn_ptr_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(fn_ptr_reg)),
                        src: MachineOperand::Symbol(name.clone()),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(closure_reg),
                            offset: 0,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(fn_ptr_reg)),
                        size: 8,
                    });
                    let zero_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(closure_reg),
                            offset: 8,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        size: 8,
                    });
                    if !use_tracked_rt {
                        self.emit_call_with_args("aot_register_closure", &[closure_reg]);
                    }
                    return closure_reg;
                } else if !self.param_names.contains(name)
                    && let Some(&stdlib_mod) = self.scope.stdlib_aliases.get(name)
                    && let Some(init_sym) = stdlib_module_init_symbol(stdlib_mod)
                {
                    self.emit_call_with_args(init_sym, &[]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                } else if name == "JSON" {
                    // Mirror interpreter: JSON is a seeded global, no import required.
                    self.emit_call_with_args("adesh_std_json_module", &[]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                } else if let Some((stdlib_mod, member_name)) =
                    self.scope.oop_named_members.get(name).cloned()
                    && let Some(init_sym) = stdlib_module_init_symbol(stdlib_mod)
                {
                    self.emit_call_with_args(init_sym, &[]);
                    let mod_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(mod_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    let str_idx = self.module.add_string(&member_name);
                    let sym_name = format!("__str_{}", str_idx);
                    let str_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                        src: MachineOperand::Symbol(sym_name),
                    });
                    self.emit_call_with_args("aot_get_field_str", &[mod_reg, str_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                } else {
                    // Silently reading 0 for undeclared variables hid real
                    // bugs; abort loudly instead.
                    self.emit_abort_with_msg(&format!("panic: undefined variable '{}'", name));
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                }
                out_reg
            }
            HirExpr::StoreVar(name, expr) => {
                if self.boxed_vars.contains(name)
                    && (self.local_vars.contains_key(name) || self.captured_vars.contains_key(name))
                {
                    let cell = self.emit_load_boxed_cell(name);
                    let val_reg = self.lower_expression(expr);
                    let payload = self.wrap_vreg_to_handle(expr, val_reg);
                    self.emit_store_cell_payload(cell, payload);
                    return val_reg;
                }
                let val_reg = self.lower_expression(expr);
                let ty = self.infer_expr_type(expr);
                if let Some((slot, existing_ty)) = self.local_vars.get(name).cloned() {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(slot),
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                    });
                    self.local_vars
                        .insert(name.clone(), (slot, ty.or(existing_ty)));
                } else if let Some(&env_off) = self.captured_vars.get(name) {
                    let env_ptr_reg = self.func.alloc_vreg();
                    let env_slot = self.closure_env_slot.expect("closure_env_slot must be set");
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(env_ptr_reg)),
                        src: MachineOperand::StackSlot(env_slot),
                    });
                    let word_bytes = self.scalar_slot_size() as u8;
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(env_ptr_reg),
                            offset: env_off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        size: word_bytes,
                    });
                } else if let Some((sym, _, is_tls)) = self.global_for(name) {
                    self.emit_global_store(&sym, val_reg, is_tls);
                } else {
                    self.check_capture(name);
                    let word_bytes = self.scalar_slot_size();
                    let slot = self.alloc_stack_slot(word_bytes);
                    let off = -(slot + word_bytes);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                    });
                    self.declare_local(name, off, ty);
                }
                val_reg
            }
            HirExpr::ObjectLiteral(entries) => {
                // A `"..."` key is an object spread: merge the source object
                // into the accumulating object (source overrides target on
                // key collision, later explicit keys override the source),
                // matching the interpreter's spread semantics.
                let has_spread = entries.iter().any(|(k, _)| k == "...");
                if has_spread {
                    let zero_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    self.emit_call_with_args("aot_make_object", &[zero_reg, zero_reg]);
                    let mut acc = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(acc)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    for (key, val_expr) in entries {
                        if key == "..." {
                            let src_handle = self.lower_to_handle(val_expr);
                            self.emit_call_with_args("aot_object_spread", &[acc, src_handle]);
                            let new_acc = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(new_acc)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            acc = new_acc;
                        } else {
                            let k_idx = self.module.add_string(key);
                            let k_sym = format!("__str_{}", k_idx);
                            let k_str_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(k_str_reg)),
                                src: MachineOperand::Symbol(k_sym),
                            });
                            let v_handle = self.lower_to_handle(val_expr);
                            self.emit_call_with_args(
                                "aot_set_field_str",
                                &[acc, k_str_reg, v_handle],
                            );
                        }
                    }
                    return acc;
                }
                let mut pairs = Vec::new();
                for (key, val_expr) in entries {
                    let k_idx = self.module.add_string(key);
                    let k_sym = format!("__str_{}", k_idx);
                    let k_str_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(k_str_reg)),
                        src: MachineOperand::Symbol(k_sym),
                    });
                    let k_handle = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_string", &[k_str_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(k_handle)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });

                    let v_handle = self.lower_to_handle(val_expr);
                    pairs.push((k_handle, v_handle));
                }

                let count = (pairs.len() * 2) as i32;
                let size = count.max(2) * 8;
                let slot = self.alloc_stack_slot(size);
                let base_off = -(slot + size);
                let fp_reg = self.frame_pointer_reg();

                for (i, (k_h, v_h)) in pairs.iter().enumerate() {
                    let k_off = base_off + (i as i32 * 16);
                    let v_off = base_off + (i as i32 * 16 + 8);
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: k_off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*k_h)),
                        size: 8,
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: v_off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*v_h)),
                        size: 8,
                    });
                }

                let ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                });
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Immediate((slot + size) as i64),
                });

                let count_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                    src: MachineOperand::Immediate(count as i64),
                });

                self.emit_call_with_args("aot_make_object", &[ptr_reg, count_reg]);

                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.func.mark_noalias(out_reg);
                out_reg
            }
            HirExpr::StructLiteral(name, fields) => {
                // Use the clean struct name (stripping __module_{id}_ prefix
                // added by link_ast for imported modules) so __struct and
                // sizeof match the interpreter across all engines.
                let clean_name = clean_type_name(&name);
                let mut all_fields = fields.clone();
                all_fields.push((
                    "__struct".to_string(),
                    HirExpr::Literal(HirLiteral::String(clean_name.to_string())),
                ));
                self.lower_expression(&HirExpr::ObjectLiteral(all_fields))
            }
            HirExpr::ArrayLiteral(elements) => {
                let mut handles = Vec::new();
                let mut spread_flags: Vec<bool> = Vec::new();
                for elem in elements {
                    let h = match elem {
                        // A spread lowers its inner expression (an array
                        // handle); the spread itself is recorded as a flag
                        // so the runtime helper flattens it into the result.
                        HirExpr::Spread(inner) => {
                            spread_flags.push(true);
                            self.lower_to_handle(inner)
                        }
                        other => {
                            spread_flags.push(false);
                            self.lower_to_handle(other)
                        }
                    };
                    handles.push(h);
                }

                let count = handles.len() as i32;
                let size = count.max(1) * 8;
                let slot = self.alloc_stack_slot(size);
                let base_off = -(slot + size);
                let fp_reg = self.frame_pointer_reg();

                for (i, h) in handles.iter().enumerate() {
                    let off = base_off + (i as i32 * 8);
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                        size: 8,
                    });
                }

                let ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                });
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Immediate((slot + size) as i64),
                });

                let count_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                    src: MachineOperand::Immediate(count as i64),
                });

                let has_spread = spread_flags.iter().any(|&f| f);
                let out_reg = self.func.alloc_vreg();
                if has_spread {
                    // Spread present: pass a parallel flags buffer and let the
                    // runtime helper flatten spread elements into the result.
                    let flags_size = size;
                    let flags_slot = self.alloc_stack_slot(flags_size);
                    let flags_base_off = -(flags_slot + flags_size);
                    for (i, &is_spread) in spread_flags.iter().enumerate() {
                        let flag_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
                            src: MachineOperand::Immediate(if is_spread { 1 } else { 0 }),
                        });
                        let off = flags_base_off + (i as i32 * 8);
                        self.emit(MachineInstruction::Store {
                            dst: MachineOperand::Memory {
                                base: MachineRegister::Physical(fp_reg),
                                offset: off,
                                index: None,
                            },
                            src: MachineOperand::Register(MachineRegister::Virtual(flag_reg)),
                            size: 8,
                        });
                    }
                    let flags_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(flags_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                    });
                    self.emit(MachineInstruction::Sub {
                        dst: MachineOperand::Register(MachineRegister::Virtual(flags_reg)),
                        src: MachineOperand::Immediate((flags_slot + flags_size) as i64),
                    });
                    self.emit_call_with_args(
                        "aot_make_array_spread",
                        &[ptr_reg, flags_reg, count_reg],
                    );
                } else {
                    self.emit_call_with_args("aot_make_array", &[ptr_reg, count_reg]);
                }

                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.func.mark_noalias(out_reg);
                out_reg
            }
            HirExpr::TupleLiteral(elements) => {
                let mut handles = Vec::new();
                for elem in elements {
                    let h = self.lower_to_handle(elem);
                    handles.push(h);
                }

                let count = handles.len() as i32;
                let size = count.max(1) * 8;
                let slot = self.alloc_stack_slot(size);
                let base_off = -(slot + size);
                let fp_reg = self.frame_pointer_reg();

                for (i, h) in handles.iter().enumerate() {
                    let off = base_off + (i as i32 * 8);
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                        size: 8,
                    });
                }

                let ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                });
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Immediate((slot + size) as i64),
                });

                let count_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                    src: MachineOperand::Immediate(count as i64),
                });

                self.emit_call_with_args("aot_make_tuple", &[ptr_reg, count_reg]);

                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::SetLiteral(elements) => {
                let mut handles = Vec::new();
                for elem in elements {
                    let h = self.lower_to_handle(elem);
                    handles.push(h);
                }

                let count = handles.len() as i32;
                let size = count.max(1) * 8;
                let slot = self.alloc_stack_slot(size);
                let base_off = -(slot + size);
                let fp_reg = self.frame_pointer_reg();

                for (i, h) in handles.iter().enumerate() {
                    let off = base_off + (i as i32 * 8);
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                        size: 8,
                    });
                }

                let ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                });
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Immediate((slot + size) as i64),
                });

                let count_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                    src: MachineOperand::Immediate(count as i64),
                });

                self.emit_call_with_args("aot_make_set", &[ptr_reg, count_reg]);

                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::MemberAccess(target, field_name) => {
                // `.len` / `.length` / `.capacity` are raw i64 queries; go through
                // `aot_len` so we never print a boxed handle id.
                if matches!(
                    field_name.as_str(),
                    "len" | "length" | "capacity" | "metadata_size"
                ) {
                    let target_handle = self.lower_to_handle(target);
                    let helper = match field_name.as_str() {
                        "capacity" => "aot_capacity",
                        "metadata_size" => "aot_metadata_size",
                        _ => "aot_len",
                    };
                    self.emit_call_with_args(helper, &[target_handle]);
                    let out_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }
                if let HirExpr::LoadVar(name) = &**target {
                    let qualified = format!("{}::{}", name, field_name);
                    if self.variant_tags.contains_key(&qualified) {
                        return self.emit_construct_enum(&qualified, None);
                    }
                    if !self.local_vars.contains_key(name)
                        && !self.captured_vars.contains_key(name)
                        && matches!(
                            self.scope.stdlib_aliases.get(name),
                            Some(&NativeStdlibModule::Math)
                        )
                    {
                        let math_const = match field_name.as_str() {
                            "PI" => Some(std::f64::consts::PI),
                            "E" => Some(std::f64::consts::E),
                            "TAU" => Some(std::f64::consts::TAU),
                            "SQRT2" => Some(std::f64::consts::SQRT_2),
                            "LN2" => Some(std::f64::consts::LN_2),
                            "LN10" => Some(std::f64::consts::LN_10),
                            _ => None,
                        };
                        if let Some(f) = math_const {
                            let out_reg = self.func.alloc_fp_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::FloatImmediate(f),
                            });
                            return out_reg;
                        }
                    }
                    // Phase 18: packed ≤16-byte POD return (e.g. libc div_t /
                    // lldiv_t). ≤8 bytes live packed in the local; 9–16 bytes
                    // store a pointer to a stack buffer holding RAX:RDX.
                    if let Some(HirType::Class(struct_name)) = self.var_type(name) {
                        if let Some(layout) = self.pod_layouts.get(&struct_name).cloned() {
                            if let Some((_, bit_off, bit_width)) =
                                layout.fields.iter().find(|(f, _, _)| f == field_name)
                            {
                                if layout.size_bits > 64
                                    || (self.target.architecture == Architecture::X86
                                        && layout.size_bits > 0)
                                {
                                    let ptr = self.lower_expression(target);
                                    let byte_off = (*bit_off / 8) as i32;
                                    let size = ((*bit_width + 7) / 8).clamp(1, 8) as u8;
                                    let out = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Load {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            out,
                                        )),
                                        src: MachineOperand::Memory {
                                            base: MachineRegister::Virtual(ptr),
                                            offset: byte_off,
                                            index: None,
                                        },
                                        size,
                                    });
                                    return out;
                                }
                                let packed = self.lower_expression(target);
                                let shifted = if *bit_off == 0 {
                                    packed
                                } else {
                                    let tmp = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            tmp,
                                        )),
                                        src: MachineOperand::Register(MachineRegister::Virtual(
                                            packed,
                                        )),
                                    });
                                    self.emit(MachineInstruction::Shr {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            tmp,
                                        )),
                                        src: MachineOperand::Immediate(*bit_off as i64),
                                    });
                                    tmp
                                };
                                let mask = if *bit_width >= 64 {
                                    !0i64
                                } else {
                                    (1i64 << bit_width) - 1
                                };
                                let out = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                                    src: MachineOperand::Register(MachineRegister::Virtual(
                                        shifted,
                                    )),
                                });
                                if mask != !0 {
                                    self.emit(MachineInstruction::And {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            out,
                                        )),
                                        src: MachineOperand::Immediate(mask),
                                    });
                                }
                                return out;
                            }
                            self.unsupported(&format!(
                                "POD struct `{struct_name}` has no field `{field_name}`"
                            ));
                        }
                    }
                }
                // Tuple / array positional fields: `t.0`, `t.1` → index access.
                if let Ok(idx) = field_name.parse::<i64>() {
                    let target_handle = self.lower_to_handle(target);
                    let idx_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(idx_reg)),
                        src: MachineOperand::Immediate(idx),
                    });
                    self.emit_call_with_args("aot_get_index", &[target_handle, idx_reg]);
                    self.emit_index_error_check();
                    let boxed = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    self.emit_call_with_args("aot_unbox", &[boxed]);
                    let out_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }
                let target_reg = self.lower_expression(target);
                let str_idx = self.module.add_string(field_name);
                let sym_name = format!("__str_{}", str_idx);
                let str_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                    src: MachineOperand::Symbol(sym_name),
                });

                self.emit_call_with_args("aot_get_field_str", &[target_reg, str_reg]);

                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                let field_ty = self.infer_expr_type(expr);
                if is_float_type(field_ty.as_ref()) {
                    let unbox_sym = if is_f32_type(field_ty.as_ref()) {
                        "aot_unbox_f32_bits"
                    } else {
                        "aot_unbox_f64_bits"
                    };
                    self.emit_call_with_args(unbox_sym, &[out_reg]);
                    let bits_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(bits_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return self.bitcast_gpr_bits_to_fp(bits_reg);
                }
                out_reg
            }
            HirExpr::Index(target, index_expr) => {
                let borrowed_inner = match self.infer_expr_type(target) {
                    Some(HirType::Borrow(inner, _))
                    | Some(HirType::BorrowImmut(inner))
                    | Some(HirType::BorrowMut(inner)) => Some(*inner),
                    _ => None,
                };
                let is_raw = self.is_raw_pointer_expr(target)
                    || matches!(
                        borrowed_inner,
                        Some(HirType::Class(ref name)) if name.starts_with('*')
                    );
                let mut target_reg = self.lower_expression(target);
                if borrowed_inner.is_some() {
                    let deref_reg = self.func.alloc_vreg();
                    let word_bytes = self.scalar_slot_size() as u8;
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(deref_reg)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(target_reg),
                            offset: 0,
                            index: None,
                        },
                        size: word_bytes,
                    });
                    target_reg = deref_reg;
                }
                if is_raw {
                    // Raw memory from `alloc()`: direct scalar-slot load (see the
                    // matching store path above).
                    let idx_reg = self.lower_expression(index_expr);
                    let idx_reg = self.emit_stack_array_check(target, idx_reg, false);
                    let addr_reg = self.emit_raw_index_address(target_reg, idx_reg);
                    let out_reg = self.func.alloc_vreg();
                    let word_bytes = self.scalar_slot_size() as u8;
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(addr_reg),
                            offset: 0,
                            index: None,
                        },
                        size: word_bytes,
                    });
                    out_reg
                } else if matches!(
                    self.infer_expr_type(index_expr),
                    Some(
                        HirType::Int
                            | HirType::I64
                            | HirType::I32
                            | HirType::I16
                            | HirType::I8
                            | HirType::U32
                            | HirType::U16
                            | HirType::U8
                    )
                ) {
                    // Prefer i64_unboxed even when native unwind is on (debug
                    // always sets enable_native_unwind). The old aot_get_index
                    // + aot_unbox path left Float as a handle word, so
                    // `aot_print_f64` / FAdd reinterpreted handle tags as
                    // denormals.
                    //
                    // Untyped containers (`Parallel.map`, `.map`, function
                    // returns) have no static element type. Unboxing a float
                    // there leaves IEEE bits in a GPR, and print/`typeof`
                    // then treat those bits as an integer. Keep the runtime
                    // handle so the value's own type survives.
                    let idx_reg = self.lower_expression(index_expr);
                    let elem_ty = self.index_elem_type(target, index_expr);
                    let keep_handle = !matches!(
                        elem_ty,
                        Some(
                            HirType::Int
                                | HirType::I64
                                | HirType::I32
                                | HirType::I16
                                | HirType::I8
                                | HirType::U64
                                | HirType::U32
                                | HirType::U16
                                | HirType::U8
                                | HirType::Float
                                | HirType::F64
                                | HirType::F32
                                | HirType::Bool
                                | HirType::Char
                                | HirType::String
                        )
                    );
                    if keep_handle {
                        let index_handle = self.wrap_vreg_to_handle(index_expr, idx_reg);
                        self.emit_call_with_args("aot_get_index", &[target_reg, index_handle]);
                        self.emit_index_error_check();
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        out_reg
                    } else {
                        // Name the element width: floats are stored in the
                        // narrowest exact width, not the static one.
                        let read_sym = match elem_ty {
                            Some(HirType::Float | HirType::F64) => "aot_get_index_f64_bits",
                            Some(HirType::F32) => "aot_get_index_f32_bits",
                            _ => "aot_get_index_i64_unboxed",
                        };
                        self.emit_call_with_args(read_sym, &[target_reg, idx_reg]);
                        self.emit_index_error_check();
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        self.maybe_bitcast_index_float_result(target, index_expr, out_reg)
                    }
                } else {
                    let index_handle = self.lower_to_handle(index_expr);

                    self.emit_call_with_args("aot_get_index", &[target_reg, index_handle]);
                    self.emit_index_error_check();

                    let out_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    // `aot_unbox` intentionally leaves Float handles boxed, so
                    // bitcasting its return value into an FP register would
                    // reinterpret the handle tag as IEEE bits.
                    let unbox_sym = match self.index_elem_type(target, index_expr) {
                        Some(HirType::Float | HirType::F64) => "aot_unbox_f64_bits",
                        Some(HirType::F32) => "aot_unbox_f32_bits",
                        _ => "aot_unbox",
                    };
                    self.emit_call_with_args(unbox_sym, &[out_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    self.maybe_bitcast_index_float_result(target, index_expr, out_reg)
                }
            }
            HirExpr::SetMember(target, field_name, val_expr) => {
                let target_reg = self.lower_expression(target);
                let str_idx = self.module.add_string(field_name);
                let sym_name = format!("__str_{}", str_idx);
                let str_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                    src: MachineOperand::Symbol(sym_name),
                });

                if self.scalar_slot_size() == 8
                    && !self.is_bigint_expr(val_expr)
                    && matches!(self.infer_expr_type(val_expr), Some(HirType::I64))
                {
                    let raw = self.lower_expression(val_expr);
                    self.emit_call_with_args("aot_set_field_i64", &[target_reg, str_reg, raw]);
                } else {
                    let val_handle = self.lower_to_handle(val_expr);
                    self.emit_call_with_args(
                        "aot_set_field_str",
                        &[target_reg, str_reg, val_handle],
                    );
                }

                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.write_back_receiver(target, target_reg);
                out_reg
            }
            HirExpr::MethodCall(target, method_name, args) => {
                let out_reg = self.func.alloc_vreg();
                if Self::is_super_expr(target) {
                    if let Some(reg) = self.lower_super_call(method_name, args) {
                        return reg;
                    }
                }
                if let (Some(operation), [arg]) =
                    (ExplicitIntOp::from_method(method_name), args.as_slice())
                    && (!self.scope.method_owners.contains_key(method_name)
                        || self.is_int_word(target))
                {
                    return self.lower_explicit_int_op(operation, target, arg);
                }
                // Match LIR/interpreter: `expr.mock(values)` seeds the input
                // playback queue, then evaluates `expr` (which consumes mocks).
                // `input.mock(...)` alone only seeds and returns null.
                if method_name == "mock" || method_name == "play" {
                    let is_ns = matches!(
                        target.as_ref(),
                        HirExpr::LoadVar(v) if v == "input" || v == "Input"
                    );
                    let mock_arg = if let Some(a) = args.first() {
                        self.lower_to_handle(a)
                    } else {
                        let zero = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(zero)),
                            src: MachineOperand::Immediate(0),
                        });
                        zero
                    };
                    self.emit_call_with_args("aot_input_mock", &[mock_arg]);
                    if is_ns {
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    return self.lower_expression(target);
                }
                if let HirExpr::LoadVar(name) = &**target {
                    // Interpreter-seeded `std` bit-intrinsic namespace.
                    if matches!(name.as_str(), "std" | "Std" | "STD") {
                        return self.emit_std_intrinsic_call(method_name, args);
                    }
                    // Locals/params shadow stdlib import aliases (`import "std:string" as s`
                    // must not steal `s.charAt` inside Time.adesh's `dateParse(s)`).
                    let stdlib_alias_live = !self.local_vars.contains_key(name)
                        && !self.captured_vars.contains_key(name)
                        && !self.param_names.contains(name);
                    if stdlib_alias_live
                        && let Some(&stdlib_mod) = self.scope.stdlib_aliases.get(name)
                    {
                        // Native OS-thread spawn/join (closures are not AST NativeFns).
                        if stdlib_mod == NativeStdlibModule::Thread
                            && matches!(method_name.as_str(), "spawn" | "spawn_named")
                        {
                            let callable = if method_name == "spawn_named" && args.len() >= 2 {
                                &args[1]
                            } else if let Some(c) = args.first() {
                                c
                            } else {
                                self.unsupported("thread.spawn expects a callable");
                                return out_reg;
                            };
                            return self.emit_native_thread_spawn(callable);
                        }
                        // Resolve a concrete native call before materializing a
                        // module object.  The latter is a compiler/JIT bridge for
                        // NativeFn namespaces and is not part of the standalone
                        // AOT runtime ABI (for example, `adesh_std_math_module`).
                        // Emitting it first makes supported calls fail during
                        // dependency-pruned stdlib generation.
                        if self.scope.enable_native_unwind
                            || self.scope.async_stdlib_aliases.contains(name)
                            || stdlib_module_init_symbol(stdlib_mod).is_none()
                        {
                            if let Some(spec) =
                                self.resolve_stdlib_call_spec(stdlib_mod, method_name, args)
                            {
                                return self.emit_stdlib_call(spec, args);
                            }
                        }
                        let prefer_spec = self.scope.async_stdlib_aliases.contains(name)
                            || stdlib_module_init_symbol(stdlib_mod).is_none();
                        // In AOT mode, only module initializers supplied by the
                        // standalone runtime are valid fallbacks.  Compiler-side
                        // NativeFn bridges (Math/JSON/Random/...) are JIT-only;
                        // let the common unsupported diagnostic fire instead of
                        // leaking an unresolvable symbol into stdlib pruning.
                        if !(self.scope.enable_native_unwind
                            && aot_runtime_module_init_symbol(stdlib_mod).is_none())
                            && prefer_spec
                        {
                            if stdlib_module_init_symbol(stdlib_mod).is_some() {
                                return self.emit_stdlib_ns_method_call(
                                    stdlib_mod,
                                    target,
                                    method_name,
                                    args,
                                );
                            }
                        } else if !(self.scope.enable_native_unwind
                            && aot_runtime_module_init_symbol(stdlib_mod).is_none())
                            && stdlib_module_init_symbol(stdlib_mod).is_some()
                        {
                            return self.emit_stdlib_ns_method_call(
                                stdlib_mod,
                                target,
                                method_name,
                                args,
                            );
                        }
                        if !(stdlib_mod == NativeStdlibModule::Collections
                            && matches!(
                                name.as_str(),
                                "Collections" | "std:Collections" | "collections"
                            ))
                        {
                            self.unsupported(format!(
                                "unknown function `{method_name}` on native standard library module `{name}`"
                            ));
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            return out_reg;
                        }
                    }
                    // Interpreter installs JSON as a bare global (no import).
                    if name == "JSON" {
                        self.emit_call_with_args("adesh_std_json_module", &[]);
                        let target_handle = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(target_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        let handles = args
                            .iter()
                            .map(|a| self.lower_to_handle(a))
                            .collect::<Vec<_>>();
                        return self.emit_runtime_method_call_ex(
                            target_handle,
                            method_name,
                            &handles,
                            false,
                        );
                    }
                    // `input` / `Input` is a bare global namespace (select/pin/confirm/…).
                    // Do not LoadVar it — that used to abort with undefined variable.
                    // Match Cranelift's dedicated `aot_input_*` ABI (not create_stdlib).
                    if name == "input" || name == "Input" {
                        let (aot_fn, arity) = match method_name.as_str() {
                            "mock" | "play" => ("aot_input_mock", 1usize),
                            "confirm" => ("aot_input_confirm", 2),
                            "password" => ("aot_input_password", 2),
                            "select" => ("aot_input_select", 3),
                            "selectEnum" => ("aot_input_select_enum", 2),
                            "selectKey" => ("aot_input_select_key", 2),
                            "checkbox" => ("aot_input_checkbox", 3),
                            "radio" => ("aot_input_radio", 3),
                            "fuzzy" => ("aot_input_fuzzy", 2),
                            "slider" => ("aot_input_slider", 5),
                            "tree" => ("aot_input_tree", 3),
                            "table" => ("aot_input_table", 4),
                            "datepicker" => ("aot_input_datepicker", 2),
                            "datetime" | "datetimepicker" => ("aot_input_datetime", 2),
                            "timepicker" => ("aot_input_timepicker", 2),
                            "color" => ("aot_input_color", 2),
                            "pin" => ("aot_input_pin", 3),
                            "diff" => ("aot_input_diff", 3),
                            "hotkey" => ("aot_input_hotkey", 2),
                            "form" => ("aot_input_form", 2),
                            _ => ("aot_input_mock", 1),
                        };
                        let mut handles: Vec<_> =
                            args.iter().map(|a| self.lower_to_handle(a)).collect();
                        while handles.len() < arity {
                            let zero = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero)),
                                src: MachineOperand::Immediate(0),
                            });
                            handles.push(zero);
                        }
                        handles.truncate(arity);
                        self.emit_call_with_args(aot_fn, &handles);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if name == "Date" && method_name == "now" {
                        self.emit_call_with_args("aot_date_now", &[]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if self.module_aliases.contains(name) {
                        // Inlined stdlib modules register statics as `IO_println`,
                        // not a bare `println` import.
                        let symbol = self
                            .scope
                            .method_owners
                            .get(method_name)
                            .and_then(|owners| {
                                owners
                                    .iter()
                                    .find(|o| o.eq_ignore_ascii_case(name))
                                    .map(|o| format!("{o}_{method_name}"))
                            })
                            .unwrap_or_else(|| method_name.to_string());
                        let mut arg_regs = Vec::new();
                        for arg in args {
                            arg_regs.push(self.lower_to_handle(arg));
                        }
                        self.emit_call_with_args(&symbol, &arg_regs);
                        let ret_ty = self
                            .fn_signatures
                            .get(&symbol)
                            .or_else(|| self.fn_signatures.get(method_name))
                            .and_then(|(_, r)| r.clone());
                        let is_ret_fp = is_float_type(ret_ty.as_ref());
                        let ret_phys = if is_ret_fp {
                            self.fp_return_reg()
                        } else {
                            self.return_reg()
                        };
                        let res_reg = if is_ret_fp {
                            self.func.alloc_fp_vreg()
                        } else {
                            self.func.alloc_vreg()
                        };
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(res_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                        });
                        return res_reg;
                    }
                    // Inlined .adesh stdlibs expose classes as namespaces
                    // (`Path.new`, `Duration.zero`, …). There is no runtime
                    // value for the class name — call `Class_method` directly.
                    let is_class_ns = self.scope.class_parents.contains_key(name)
                        || self.scope.class_fields.contains_key(name)
                        || self
                            .scope
                            .method_owners
                            .get(method_name)
                            .map(|owners| owners.iter().any(|o| o == name))
                            .unwrap_or(false);
                    if is_class_ns {
                        let symbol = format!("{name}_{method_name}");
                        let arg_regs = if self.fn_signatures.contains_key(&symbol) {
                            let values = self.lower_arguments(args);
                            self.coerce_arguments(&symbol, args, &values)
                        } else {
                            args.iter().map(|arg| self.lower_to_handle(arg)).collect()
                        };
                        self.emit_call_with_args(&symbol, &arg_regs);
                        if is_float_type(
                            self.fn_signatures
                                .get(&symbol)
                                .and_then(|(_, ret)| ret.as_ref()),
                        ) {
                            let result = self.func.alloc_fp_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(result)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    self.fp_return_reg(),
                                )),
                            });
                            return result;
                        }
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                self.return_reg(),
                            )),
                        });
                        return out_reg;
                    }
                    let qualified = format!("{}::{}", name, method_name);
                    if self.variant_tags.contains_key(&qualified) {
                        let saved_non_esc = std::mem::take(&mut self.current_let_non_escaping);
                        let payload_reg = self.emit_enum_payload_handle(args);
                        self.current_let_non_escaping = saved_non_esc;
                        return self.emit_construct_enum(&qualified, payload_reg);
                    }
                    if name == "input" && (method_name == "mock" || method_name == "play") {
                        let handle = if !args.is_empty() {
                            self.lower_to_handle(&args[0])
                        } else {
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            zero_reg
                        };
                        self.emit_call_with_args("aot_input_mock", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    if name == "Parallel" && method_name == "forEach" && args.len() >= 3 {
                        let start_reg = self.lower_expression(&args[0]);
                        let end_reg = self.lower_expression(&args[1]);
                        let cb_reg = self.lower_expression(&args[2]);
                        self.emit_call_with_args(
                            "aot_parallel_for_each",
                            &[start_reg, end_reg, cb_reg],
                        );
                        self.emit_index_error_check();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    if name == "Collections" || name == "std:Collections" || name == "collections" {
                        let str_idx = self.module.add_string(method_name);
                        let sym_name = format!("__str_{}", str_idx);
                        let str_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                            src: MachineOperand::Symbol(sym_name),
                        });
                        let type_handle = self.func.alloc_vreg();
                        self.emit_call_with_args("aot_make_string", &[str_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(type_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });

                        let mut handles = Vec::new();
                        for arg in args {
                            let h = self.lower_to_handle(arg);
                            handles.push(h);
                        }

                        let count = handles.len() as i32;
                        let size = count.max(1) * 8;
                        let slot = self.alloc_stack_slot(size);
                        let base_off = -(slot + size);
                        let fp_reg = self.frame_pointer_reg();

                        for (i, h) in handles.iter().enumerate() {
                            let off = base_off + (i as i32 * 8);
                            self.emit(MachineInstruction::Store {
                                dst: MachineOperand::Memory {
                                    base: MachineRegister::Physical(fp_reg),
                                    offset: off,
                                    index: None,
                                },
                                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                                size: 8,
                            });
                        }

                        let ptr_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                        });
                        self.emit(MachineInstruction::Sub {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                            src: MachineOperand::Immediate((slot + size) as i64),
                        });

                        let count_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                            src: MachineOperand::Immediate(count as i64),
                        });

                        self.emit_call_with_args(
                            "aot_collections_new",
                            &[type_handle, ptr_reg, count_reg],
                        );
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                }
                if method_name == "forEach" && !args.is_empty() {
                    let target_handle = self.lower_to_handle(target);
                    let cb_reg = self.lower_expression(&args[0]);
                    self.emit_call_with_args("aot_array_for_each", &[target_handle, cb_reg]);
                    self.emit_index_error_check();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    return out_reg;
                }

                // Native closure higher-order array ops (stubs in runtime_filter/map
                // would otherwise return the original array / seed unchanged).
                let is_user_method = self.scope.method_owners.contains_key(method_name)
                    && !matches!(self.infer_expr_type(target), Some(HirType::Array(..)));
                if !is_user_method
                    && matches!(method_name.as_str(), "filter" | "map")
                    && args.len() == 1
                {
                    let target_handle = self.lower_to_handle(target);
                    let cb_reg = self.lower_expression(&args[0]);
                    let helper = if method_name == "filter" {
                        "aot_array_filter"
                    } else {
                        "aot_array_map"
                    };
                    self.emit_call_with_args(helper, &[target_handle, cb_reg]);
                    self.emit_index_error_check();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }
                let query = ["some", "every", "find", "findIndex"]
                    .iter()
                    .position(|name| name == method_name);
                if let Some(query) = query
                    && !is_user_method
                    && args.len() == 1
                    && !matches!(self.infer_expr_type(target), Some(HirType::String))
                    && !matches!(self.infer_expr_type(&args[0]), Some(HirType::String))
                {
                    let target_handle = self.lower_to_handle(target);
                    let callback = self.lower_expression(&args[0]);
                    let query_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(query_reg)),
                        src: MachineOperand::Immediate(query as i64),
                    });
                    self.emit_call_with_args(
                        "aot_array_query",
                        &[target_handle, callback, query_reg],
                    );
                    self.emit_index_error_check();
                    let ret = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(ret)),
                    });
                    return out_reg;
                }
                if !is_user_method && method_name == "reduce" && args.len() == 2 {
                    let target_handle = self.lower_to_handle(target);
                    let cb_reg = self.lower_expression(&args[0]);
                    let init_handle = self.lower_to_handle(&args[1]);
                    self.emit_call_with_args(
                        "aot_array_reduce",
                        &[target_handle, cb_reg, init_handle],
                    );
                    self.emit_index_error_check();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    self.emit_call_with_args("aot_unbox", &[out_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }

                // Fast path: collection/string length helpers return a raw i64
                // from `aot_len`/`aot_capacity` (same as free-function `len(x)`).
                // Avoids the aot_call_method → stdlib Number/Float round-trip.
                if !is_user_method
                    && args.is_empty()
                    && matches!(
                        method_name.as_str(),
                        "len" | "length" | "capacity" | "metadata_size"
                    )
                {
                    let target_handle = self.lower_to_handle(target);
                    let helper = match method_name.as_str() {
                        "capacity" => "aot_capacity",
                        "metadata_size" => "aot_metadata_size",
                        _ => "aot_len",
                    };
                    self.emit_call_with_args(helper, &[target_handle]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }

                if matches!(
                    method_name.as_str(),
                    "strong_count" | "weak_count" | "is_alive" | "upgrade"
                ) && args.is_empty()
                    && (matches!(
                        self.infer_expr_type(target),
                        Some(HirType::Shared(_) | HirType::Weak(_))
                    ) || (matches!(
                        self.infer_expr_type(target),
                        None | Some(HirType::Any | HirType::Unknown)
                    ) && !self.scope.method_owners.contains_key(method_name)))
                {
                    let target_reg = self.lower_expression(target);
                    match method_name.as_str() {
                        "strong_count" | "weak_count" => {
                            let helper = if method_name == "strong_count" {
                                "adesh_rt_arc_strong_count"
                            } else {
                                "adesh_rt_arc_weak_count"
                            };
                            self.emit_call_with_args(helper, &[target_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    self.return_reg(),
                                )),
                            });
                        }
                        "is_alive" => {
                            self.emit_call_with_args("adesh_rt_arc_strong_count", &[target_reg]);
                            let sc_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(sc_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    self.return_reg(),
                                )),
                            });
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            self.emit(MachineInstruction::Compare {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(sc_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::GreaterThan,
                            });
                        }
                        "upgrade" => {
                            self.emit_call_with_args("adesh_rt_arc_strong_count", &[target_reg]);
                            let sc_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(sc_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    self.return_reg(),
                                )),
                            });
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            self.emit(MachineInstruction::Compare {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(sc_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                            });
                            let dead_lbl = self.fresh_label("arc_upgrade_dead");
                            let end_lbl = self.fresh_label("arc_upgrade_end");
                            self.emit(MachineInstruction::BranchCc {
                                cc: ConditionCode::LessOrEqual,
                                target: dead_lbl.clone(),
                            });
                            self.emit_call_with_args("adesh_rt_arc_clone", &[target_reg]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    self.return_reg(),
                                )),
                            });
                            self.emit(MachineInstruction::Branch {
                                target: end_lbl.clone(),
                            });
                            let dead_id = self.func.create_block(&dead_lbl);
                            self.current_block_id = dead_id;
                            self.emit_call_with_args("aot_make_null", &[]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    self.return_reg(),
                                )),
                            });
                            let end_id = self.func.create_block(&end_lbl);
                            self.current_block_id = end_id;
                        }
                        _ => unreachable!(),
                    }
                    return out_reg;
                }

                // `h.join()` after `thread.spawn` / language `spawn`.
                if method_name == "join"
                    && args.is_empty()
                    && matches!(
                        target.as_ref(),
                        HirExpr::LoadVar(n) if self.thread_handles.contains(n)
                    )
                {
                    let handle_reg = self.lower_expression(target);
                    self.emit_call_with_args("adesh_thread_join", &[handle_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
                    });
                    return out_reg;
                }

                if let Some(owners) = self.scope.method_owners.get(method_name).cloned()
                    && !matches!(
                        self.infer_expr_type(target),
                        Some(
                            HirType::String
                                | HirType::Array(..)
                                | HirType::Dict(..)
                                | HirType::Set(..)
                                | HirType::Tuple(..)
                        )
                    )
                {
                    return self.lower_class_method_call(target, method_name, args, &owners);
                }

                // Otherwise dispatch via runtime aot_call_method
                let target_handle = self.lower_to_handle(target);
                let str_idx = self.module.add_string(method_name);
                let sym_name = format!("__str_{}", str_idx);
                let str_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                    src: MachineOperand::Symbol(sym_name),
                });
                let method_handle = self.func.alloc_vreg();
                self.emit_call_with_args("aot_make_string", &[str_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(method_handle)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });

                let mut handles = Vec::new();
                // `a.push(x)`, `a.append(x)` and `a.insert(i, x)` store their
                // last argument as an element.
                let element = matches!(method_name.as_str(), "push" | "append" | "insert")
                    .then(|| self.array_elem_type(target))
                    .flatten();
                for (i, arg) in args.iter().enumerate() {
                    let h = match &element {
                        Some(ty) if i + 1 == args.len() => self.lower_element(arg, ty),
                        _ => self.lower_to_handle(arg),
                    };
                    handles.push(h);
                }

                let count = handles.len() as i32;
                let size = count.max(1) * 8;
                let slot = self.alloc_stack_slot(size);
                let base_off = -(slot + size);
                let fp_reg = self.frame_pointer_reg();

                for (i, h) in handles.iter().enumerate() {
                    let off = base_off + (i as i32 * 8);
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Physical(fp_reg),
                            offset: off,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                        size: 8,
                    });
                }

                let ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                });
                self.emit(MachineInstruction::Sub {
                    dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                    src: MachineOperand::Immediate((slot + size) as i64),
                });

                let count_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                    src: MachineOperand::Immediate(count as i64),
                });

                self.emit_call_with_args(
                    "aot_call_method",
                    &[target_handle, method_handle, ptr_reg, count_reg],
                );
                if method_can_fail(method_name) {
                    // See `method_can_fail`.
                    self.emit_index_error_check();
                }
                // aot_call_method returns a boxed handle even for int/bool
                // results (`q.len()`, `set.contains(x)`); unbox so callers see
                // the raw word like every other result path.
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit_call_with_args("aot_unbox", &[out_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                if changes_receiver(method_name) {
                    self.write_back_receiver(target, target_handle);
                }
                out_reg
            }
            HirExpr::Lambda(params, body, is_async) => {
                if *is_async {
                    self.unsupported("async lambda (the native backend has no async runtime)");
                }
                let lambda_name = format!("__lambda_{}_{}", self.func.name, self.label_counter);
                self.label_counter += 1;
                let mut lambda_func = MachineFunction::new(&lambda_name);
                lambda_func.is_exported = true;
                let enclosing = self.locals_for_nested();
                let captured = collect_lambda_captures(body, params, &enclosing);
                let capture_types: HashMap<String, HirType> = captured
                    .iter()
                    .filter(|name| !self.boxed_vars.contains(*name))
                    .filter_map(|name| self.var_type(name).map(|ty| (name.clone(), ty)))
                    .collect();

                {
                    let mut lambda_ctx =
                        FunctionLoweringContext::new(&mut lambda_func, self.module, self.target);
                    lambda_ctx.diagnostics = self.diagnostics.clone();
                    lambda_ctx.enclosing_locals = enclosing;
                    lambda_ctx.variant_tags = self.variant_tags.clone();
                    lambda_ctx.fn_signatures = self.fn_signatures.clone();
                    lambda_ctx.module_aliases = self.module_aliases.clone();
                    lambda_ctx.rest_functions = self.rest_functions.clone();
                    lambda_ctx.foreign_param_types = self.foreign_param_types.clone();
                    lambda_ctx.foreign_variadic = self.foreign_variadic.clone();
                    lambda_ctx.pod_layouts = self.pod_layouts.clone();
                    lambda_ctx.scope = self.scope.clone();
                    lambda_ctx.is_lambda_body = true;

                    if !captured.is_empty() {
                        let env_slot = lambda_ctx.alloc_stack_slot(8);
                        let env_off = -(env_slot + 8);
                        lambda_ctx.closure_env_slot = Some(env_off);
                        // Save incoming static-chain closure pointer (R10/X10/t3)
                        let env_reg = lambda_ctx.closure_env_reg();
                        lambda_ctx.emit(MachineInstruction::Move {
                            dst: MachineOperand::StackSlot(env_off),
                            src: MachineOperand::Register(MachineRegister::Physical(env_reg)),
                        });
                        for (i, name) in captured.iter().enumerate() {
                            let off = (8 + 8 * i) as i32;
                            lambda_ctx.captured_vars.insert(name.clone(), off);
                            if let Some(ty) = capture_types.get(name) {
                                lambda_ctx
                                    .captured_var_types
                                    .insert(name.clone(), ty.clone());
                            }
                        }
                    }

                    // Classify params through the calling convention so float
                    // params arrive in XMM registers and stack args use the
                    // convention's RBP-relative offsets (matches the caller,
                    // which lowers indirect calls via classify_args).
                    let param_abi_types: Vec<AbiType> = params
                        .iter()
                        .map(|(_, p_ty)| hir_type_to_abi_type(p_ty.as_ref()))
                        .collect();
                    let arg_locations = lambda_ctx
                        .call_conv
                        .classify_incoming_abi_args(&param_abi_types);
                    for (idx, (p_name, p_ty)) in params.iter().enumerate() {
                        let slot = lambda_ctx.alloc_stack_slot(8);
                        let off = -(slot + 8);
                        match &arg_locations[idx] {
                            ArgumentLocation::Register(p_reg)
                            | ArgumentLocation::FloatRegister(p_reg)
                            | ArgumentLocation::VectorRegister(p_reg)
                            | ArgumentLocation::IndirectByReference(p_reg) => {
                                lambda_ctx.emit(MachineInstruction::Move {
                                    dst: MachineOperand::StackSlot(off),
                                    src: MachineOperand::Register(MachineRegister::Physical(
                                        *p_reg,
                                    )),
                                });
                            }
                            ArgumentLocation::Stack(stack_arg)
                            | ArgumentLocation::IndirectStack(stack_arg) => {
                                let word_bytes = lambda_ctx.scalar_slot_size() as u8;
                                lambda_ctx.emit(MachineInstruction::Load {
                                    dst: MachineOperand::StackSlot(off),
                                    src: MachineOperand::Memory {
                                        base: MachineRegister::Physical(
                                            lambda_ctx.frame_pointer_reg(),
                                        ),
                                        offset: stack_arg.offset,
                                        index: None,
                                    },
                                    size: word_bytes,
                                });
                            }
                            ArgumentLocation::Pair(r1, _) => {
                                lambda_ctx.emit(MachineInstruction::Move {
                                    dst: MachineOperand::StackSlot(off),
                                    src: MachineOperand::Register(MachineRegister::Physical(*r1)),
                                });
                            }
                        }
                        lambda_ctx.declare_local(p_name, off, p_ty.clone());
                        lambda_ctx.param_names.insert(p_name.clone());
                    }
                    lambda_ctx.escaping_vars = compute_escaping_vars(body);
                    // Captured cells keep box/unbox semantics inside the lambda;
                    // also box any locals this lambda itself nests further.
                    let mut lambda_boxed = compute_boxed_vars(body);
                    for name in &captured {
                        if self.boxed_vars.contains(name) {
                            lambda_boxed.insert(name.clone());
                        }
                    }
                    lambda_ctx.boxed_vars = lambda_boxed;
                    lambda_ctx.enter_tracked_scope();
                    for stmt in body.iter() {
                        lambda_ctx.lower_statement(stmt);
                    }
                    // Flush any defers registered in the lambda body before
                    // the synthesized return (explicit returns already drained
                    // the stack).
                    lambda_ctx.run_defers();
                    lambda_ctx.cleanup_all_local_handles(None);
                    lambda_ctx.exit_all_tracked_scopes();
                    lambda_ctx.emit(MachineInstruction::Return);
                    lambda_ctx.strip_unneeded_tracked_scopes();
                    lambda_ctx.finalize_eh_landing_pads();
                }
                self.module.add_function(lambda_func);

                // Allocate closure on the heap: size is at least 16, or 8 * (1 + captured.len())
                let non_esc = std::mem::take(&mut self.current_let_non_escaping);
                let use_tracked_rt = self
                    .target
                    .arch_descriptor()
                    .runtime_capabilities
                    .allocation;
                let closure_size = ((1 + captured.len()) * 8).max(16);
                let size_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(size_reg)),
                    src: MachineOperand::Immediate(closure_size as i64),
                });
                if use_tracked_rt {
                    let alloc_sym = if non_esc {
                        "adesh_rt_alloc_scoped_closure"
                    } else {
                        "adesh_rt_alloc_closure"
                    };
                    self.emit_call_with_args(alloc_sym, &[size_reg]);
                } else {
                    self.emit_call_with_args("aot_alloc", &[size_reg]);
                }
                let closure_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(closure_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });

                // Store fn_ptr at offset 0
                let fn_ptr_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(fn_ptr_reg)),
                    src: MachineOperand::Symbol(lambda_name),
                });
                self.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Virtual(closure_reg),
                        offset: 0,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(fn_ptr_reg)),
                    size: 8,
                });

                // Store captured variables
                for (i, name) in captured.iter().enumerate() {
                    let val_reg = if let Some(&(slot, _)) = self.local_vars.get(name) {
                        let r = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::StackSlot(slot),
                        });
                        r
                    } else if let Some(&env_off) = self.captured_vars.get(name) {
                        let r = self.func.alloc_vreg();
                        let env_ptr_reg = self.func.alloc_vreg();
                        let env_slot = self.closure_env_slot.expect("closure_env_slot must be set");
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(env_ptr_reg)),
                            src: MachineOperand::StackSlot(env_slot),
                        });
                        self.emit(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::Memory {
                                base: MachineRegister::Virtual(env_ptr_reg),
                                offset: env_off,
                                index: None,
                            },
                            size: 8,
                        });
                        r
                    } else {
                        let r = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::Immediate(0),
                        });
                        r
                    };

                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(closure_reg),
                            offset: (8 + 8 * i) as i32,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        size: 8,
                    });
                }

                if captured.is_empty() {
                    let zero_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(closure_reg),
                            offset: 8,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        size: 8,
                    });
                }

                if !use_tracked_rt {
                    self.emit_call_with_args("aot_register_closure", &[closure_reg]);
                }
                closure_reg
            }
            HirExpr::Conditional(cond, then_b, else_b) => {
                let cond_reg = self.lower_expression(cond);
                let then_lbl = self.fresh_label("cond_then");
                let else_lbl = self.fresh_label("cond_else");
                let end_lbl = self.fresh_label("cond_end");
                let ty = self.infer_expr_type(expr);
                let out_reg = if is_float_type(ty.as_ref()) {
                    self.func.alloc_fp_vreg()
                } else {
                    self.func.alloc_vreg()
                };

                self.emit_truthiness_test(cond, cond_reg);
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::Equal,
                    target: else_lbl.clone(),
                });
                self.emit(MachineInstruction::Branch {
                    target: then_lbl.clone(),
                });
                for (label, arm) in [(then_lbl, then_b), (else_lbl, else_b)] {
                    self.current_block_id = self.func.create_block(&label);
                    let value = self.lower_conditional_arm(arm, ty.as_ref());
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Virtual(value)),
                    });
                    self.emit(MachineInstruction::Branch {
                        target: end_lbl.clone(),
                    });
                }
                self.current_block_id = self.func.create_block(&end_lbl);
                out_reg
            }
            HirExpr::Update(inner, is_inc, is_prefix) => {
                if let HirExpr::LoadVar(name) = &**inner {
                    if self.boxed_vars.contains(name)
                        && (self.local_vars.contains_key(name)
                            || self.captured_vars.contains_key(name))
                    {
                        let cell = self.emit_load_boxed_cell(name);
                        let val_reg = self.emit_unbox_cell_payload(cell);
                        let new_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        });
                        self.emit_step_by_one(new_reg, inner, *is_inc);
                        let payload = self.wrap_vreg_to_handle(inner, new_reg);
                        self.emit_store_cell_payload(cell, payload);
                        if *is_prefix { new_reg } else { val_reg }
                    } else if let Some((slot, existing_ty)) = self.local_vars.get(name).cloned() {
                        let val_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                            src: MachineOperand::StackSlot(slot),
                        });
                        let new_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        });
                        self.emit_step_by_one(new_reg, inner, *is_inc);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::StackSlot(slot),
                            src: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                        });
                        self.declare_local(name, slot, existing_ty);
                        if *is_prefix { new_reg } else { val_reg }
                    } else if let Some(&env_off) = self.captured_vars.get(name) {
                        let env_ptr_reg = self.func.alloc_vreg();
                        let env_slot = self.closure_env_slot.expect("closure_env_slot must be set");
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(env_ptr_reg)),
                            src: MachineOperand::StackSlot(env_slot),
                        });
                        let val_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                            src: MachineOperand::Memory {
                                base: MachineRegister::Virtual(env_ptr_reg),
                                offset: env_off,
                                index: None,
                            },
                            size: 8,
                        });
                        let new_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        });
                        self.emit_step_by_one(new_reg, inner, *is_inc);
                        self.emit(MachineInstruction::Store {
                            dst: MachineOperand::Memory {
                                base: MachineRegister::Virtual(env_ptr_reg),
                                offset: env_off,
                                index: None,
                            },
                            src: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                            size: 8,
                        });
                        if *is_prefix { new_reg } else { val_reg }
                    } else if let Some((sym, _, is_tls)) = self.global_for(name) {
                        let val_reg = self.emit_global_load(&sym, false, is_tls);
                        let new_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        });
                        self.emit_step_by_one(new_reg, inner, *is_inc);
                        self.emit_global_store(&sym, new_reg, is_tls);
                        if *is_prefix { new_reg } else { val_reg }
                    } else {
                        self.emit_abort_with_msg("panic: ++/-- of undeclared variable");
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        out_reg
                    }
                } else if let HirExpr::Index(container, index_expr) = &**inner {
                    // `arr[i]++` / `a[k]--`: fetch element, adjust, store back.
                    let obj_reg = self.lower_expression(container);
                    let index_handle = self.lower_to_handle(index_expr);
                    self.emit_call_with_args("aot_get_index", &[obj_reg, index_handle]);
                    self.emit_index_error_check();
                    let val_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    self.emit_call_with_args("aot_unbox", &[val_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    let new_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(new_reg)),
                        src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                    });
                    self.emit_step_by_one(new_reg, inner, *is_inc);
                    self.emit_call_with_args("aot_set_index", &[obj_reg, index_handle, new_reg]);
                    self.emit_index_error_check();
                    if *is_prefix { new_reg } else { val_reg }
                } else {
                    self.emit_abort_with_msg("panic: ++/-- target must be a variable or index");
                    let out_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    out_reg
                }
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                if matches!(op, BinOp::And | BinOp::Or) {
                    // Short-circuiting logic: the right operand (and its side
                    // effects) must only execute when the left operand has
                    // not already decided the result.
                    return self.lower_logical_short_circuit(lhs, op, rhs);
                }
                if matches!(op, BinOp::Instanceof) {
                    let l_reg = self.lower_expression(lhs);
                    let class_reg = match &**rhs {
                        // A bare class name is not a runtime value here.
                        HirExpr::LoadVar(name)
                            if !self.local_vars.contains_key(name)
                                && !self.captured_vars.contains_key(name)
                                && self.global_for(name).is_none() =>
                        {
                            self.lower_literal(&HirLiteral::String(name.clone()))
                        }
                        other => self.lower_to_handle(other),
                    };
                    let out_reg = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_instanceof", &[l_reg, class_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }
                if self
                    .target
                    .arch_descriptor()
                    .runtime_capabilities
                    .allocation
                    && (matches!(op, BinOp::StrictEq | BinOp::StrictNe)
                        || (matches!(op, BinOp::Eq | BinOp::Ne)
                            && (matches!(self.infer_expr_type(lhs), Some(HirType::Bool))
                                || matches!(self.infer_expr_type(rhs), Some(HirType::Bool)))))
                {
                    let l_handle = self.lower_to_handle(lhs);
                    let r_handle = self.lower_to_handle(rhs);
                    let out_reg = self.func.alloc_vreg();
                    let helper = if matches!(op, BinOp::StrictEq | BinOp::StrictNe) {
                        "aot_value_strict_eq"
                    } else {
                        "aot_value_eq"
                    };
                    self.emit_call_with_args(helper, &[l_handle, r_handle]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    if matches!(op, BinOp::Ne | BinOp::StrictNe) {
                        self.emit(MachineInstruction::Xor {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(1),
                        });
                    }
                    return out_reg;
                }
                if matches!(
                    op,
                    BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::Div
                        | BinOp::Mod
                        | BinOp::Eq
                        | BinOp::StrictEq
                        | BinOp::Ne
                        | BinOp::StrictNe
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                ) && (self.is_bigint_expr(lhs) || self.is_bigint_expr(rhs))
                {
                    let l_handle = self.lower_to_handle(lhs);
                    let r_handle = self.lower_to_handle(rhs);
                    let out_reg = self.func.alloc_vreg();
                    if let Some(helper) = match op {
                        BinOp::Add => Some("aot_bigint_add"),
                        BinOp::Sub => Some("aot_bigint_sub"),
                        BinOp::Mul => Some("aot_bigint_mul"),
                        BinOp::Div => Some("aot_bigint_div"),
                        BinOp::Mod => Some("aot_bigint_mod"),
                        _ => None,
                    } {
                        self.emit_call_with_args(helper, &[l_handle, r_handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    } else {
                        self.emit_call_with_args("aot_bigint_cmp", &[l_handle, r_handle]);
                        let ord_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ord_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        let cc = match op {
                            BinOp::Eq | BinOp::StrictEq => ConditionCode::Equal,
                            BinOp::Ne | BinOp::StrictNe => ConditionCode::NotEqual,
                            BinOp::Lt => ConditionCode::LessThan,
                            BinOp::Le => ConditionCode::LessOrEqual,
                            BinOp::Gt => ConditionCode::GreaterThan,
                            BinOp::Ge => ConditionCode::GreaterOrEqual,
                            _ => unreachable!(),
                        };
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(ord_reg)),
                            rhs: MachineOperand::Immediate(0),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc,
                        });
                        self.emit(MachineInstruction::And {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(1),
                        });
                    }
                    return out_reg;
                }
                let mut l_reg = self.lower_expression(lhs);
                let mut r_reg = self.lower_expression(rhs);
                let l_is_fp = self.is_expr_float(lhs, l_reg);
                let r_is_fp = self.is_expr_float(rhs, r_reg);
                let is_str_concat = matches!(op, BinOp::Add)
                    && (matches!(self.infer_expr_type(lhs), Some(HirType::String))
                        || matches!(self.infer_expr_type(rhs), Some(HirType::String)));
                let is_fp = !is_str_concat && (l_is_fp || r_is_fp);

                if !is_fp && self.has_legalized_32bit() {
                    let lw = self.func.vreg_width(l_reg, 2);
                    let rw = self.func.vreg_width(r_reg, 2);
                    if lw == 4 && rw != 4 {
                        let r_ty = self.normalize_target_int_type(rhs, self.infer_expr_type(rhs));
                        r_reg =
                            self.widen_to_32_if_needed(r_reg, r_ty.as_ref(), Some(&HirType::I32));
                    } else if rw == 4 && lw != 4 {
                        let l_ty = self.normalize_target_int_type(lhs, self.infer_expr_type(lhs));
                        l_reg =
                            self.widen_to_32_if_needed(l_reg, l_ty.as_ref(), Some(&HirType::I32));
                    }
                }

                if !is_fp {
                    if let Some(folded_val) = eval_const_expr(expr)
                        && self.constant_fits_operands(folded_val, op, lhs, rhs)
                    {
                        let out_reg = self.func.alloc_vreg();
                        if ((self.is_avr() || self.target.architecture == Architecture::I8086)
                            && !(i16::MIN as i64..=u16::MAX as i64).contains(&folded_val))
                            || (self.is_dsp56000()
                                && !(-(1 << 23)..=(1 << 24) - 1).contains(&folded_val))
                        {
                            self.func.set_vreg_width(out_reg, 4);
                        }
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(folded_val),
                        });
                        return out_reg;
                    }
                }

                if is_fp {
                    // Integers adopt the format of the float operand; f32 with
                    // f64 is computed as f64.
                    let is_f64 = |ctx: &Self, e: &HirExpr, fp: bool| fp && !ctx.is_expr_f32(e);
                    let is_single = (l_is_fp || r_is_fp)
                        && !is_f64(self, lhs, l_is_fp)
                        && !is_f64(self, rhs, r_is_fp);
                    if !is_single {
                        for (operand, is_float, value) in
                            [(lhs, l_is_fp, &mut l_reg), (rhs, r_is_fp, &mut r_reg)]
                        {
                            if is_float && self.is_expr_f32(operand) {
                                *value = self.coerce_argument(operand, *value, Some(&HirType::F64));
                            }
                        }
                    }

                    // If one operand is integer and one is float, cast the integer to float
                    if !l_is_fp {
                        l_reg = self.numeric_operand_to_float(lhs, l_reg, is_single);
                    }
                    if !r_is_fp {
                        r_reg = self.numeric_operand_to_float(rhs, r_reg, is_single);
                    }

                    let size = if is_single { 4 } else { 8 };
                    match op {
                        BinOp::Mod if self.scalar_slot_size() == 8 => {
                            return self.emit_float_mod(l_reg, r_reg, is_single);
                        }
                        BinOp::Add => {
                            let out_reg = self.func.alloc_fp_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            });
                            self.emit(MachineInstruction::FAdd {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            return out_reg;
                        }
                        BinOp::Sub => {
                            let out_reg = self.func.alloc_fp_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            });
                            self.emit(MachineInstruction::FSub {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            return out_reg;
                        }
                        BinOp::Mul => {
                            let out_reg = self.func.alloc_fp_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            });
                            self.emit(MachineInstruction::FMul {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            return out_reg;
                        }
                        BinOp::Div | BinOp::IntDiv => {
                            let out_reg = self.func.alloc_fp_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            });
                            self.emit(MachineInstruction::FDiv {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            return out_reg;
                        }
                        BinOp::Eq | BinOp::StrictEq => {
                            let out_reg = self.func.alloc_vreg();
                            let tmp_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::Equal,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                                cc: ConditionCode::NotParity,
                            });
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                            });
                            return out_reg;
                        }
                        BinOp::Ne | BinOp::StrictNe => {
                            let out_reg = self.func.alloc_vreg();
                            let tmp_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::NotEqual,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                                cc: ConditionCode::Parity,
                            });
                            self.emit(MachineInstruction::Or {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                            });
                            return out_reg;
                        }
                        BinOp::Lt => {
                            let out_reg = self.func.alloc_vreg();
                            let tmp_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::Below,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                                cc: ConditionCode::NotParity,
                            });
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                            });
                            return out_reg;
                        }
                        BinOp::Le => {
                            let out_reg = self.func.alloc_vreg();
                            let tmp_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::BelowOrEqual,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                                cc: ConditionCode::NotParity,
                            });
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                            });
                            return out_reg;
                        }
                        BinOp::Gt => {
                            let out_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::Above,
                            });
                            return out_reg;
                        }
                        BinOp::Ge => {
                            let out_reg = self.func.alloc_vreg();
                            let tmp_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                                size,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::AboveOrEqual,
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                                cc: ConditionCode::NotParity,
                            });
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(tmp_reg)),
                            });
                            return out_reg;
                        }
                        _ => {}
                    }
                }

                let out_reg = self.func.alloc_vreg();
                let is_cmp_or_in = matches!(
                    op,
                    BinOp::Eq
                        | BinOp::StrictEq
                        | BinOp::Ne
                        | BinOp::StrictNe
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                        | BinOp::In
                );
                if self.has_legalized_32bit()
                    && (self.func.vreg_width(l_reg, 2) == 4 || self.func.vreg_width(r_reg, 2) == 4)
                    && !is_cmp_or_in
                {
                    self.func.set_vreg_width(out_reg, 4);
                }

                if !is_cmp_or_in {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                    });
                }

                if matches!(
                    op,
                    BinOp::Eq | BinOp::StrictEq | BinOp::Ne | BinOp::StrictNe
                ) {
                    if !self
                        .target
                        .arch_descriptor()
                        .runtime_capabilities
                        .allocation
                        || (self.is_guaranteed_raw_int(lhs) && self.is_guaranteed_raw_int(rhs))
                    {
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: if matches!(op, BinOp::Ne | BinOp::StrictNe) {
                                ConditionCode::NotEqual
                            } else {
                                ConditionCode::Equal
                            },
                        });
                        return out_reg;
                    }
                    // Always use value equality (handles, strings, numeric
                    // variants). Raw machine Compare mis-handles array-element
                    // loads vs typed params (`16 == 16` → false when one side
                    // is still a tagged handle word).
                    let l_h = self.wrap_vreg_to_handle(lhs, l_reg);
                    let r_h = self.wrap_vreg_to_handle(rhs, r_reg);
                    self.emit_call_with_args("aot_value_eq", &[l_h, r_h]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    if matches!(op, BinOp::Ne | BinOp::StrictNe) {
                        self.emit(MachineInstruction::Xor {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(1),
                        });
                    }
                    return out_reg;
                }

                if !is_fp
                    && (self.i128_pairs.contains_key(&l_reg)
                        || self.i128_pairs.contains_key(&r_reg))
                    && matches!(
                        op,
                        BinOp::Add | BinOp::Sub | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor
                    )
                {
                    let l_hi = self.i128_pairs.get(&l_reg).copied().unwrap_or_else(|| {
                        let h = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                            src: MachineOperand::Immediate(0),
                        });
                        h
                    });
                    let r_hi = self.i128_pairs.get(&r_reg).copied().unwrap_or_else(|| {
                        let h = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                            src: MachineOperand::Immediate(0),
                        });
                        h
                    });
                    let out_lo = self.func.alloc_vreg();
                    let out_hi = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_lo)),
                        src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                    });
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_hi)),
                        src: MachineOperand::Register(MachineRegister::Virtual(l_hi)),
                    });
                    match op {
                        BinOp::Add => {
                            self.emit(MachineInstruction::Add {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_lo)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                            self.emit(MachineInstruction::AddWithCarry {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_hi)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_hi)),
                            });
                        }
                        BinOp::Sub => {
                            self.emit(MachineInstruction::Sub {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_lo)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                            self.emit(MachineInstruction::SubWithBorrow {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_hi)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_hi)),
                            });
                        }
                        BinOp::BitAnd => {
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_lo)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_hi)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_hi)),
                            });
                        }
                        BinOp::BitOr => {
                            self.emit(MachineInstruction::Or {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_lo)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                            self.emit(MachineInstruction::Or {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_hi)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_hi)),
                            });
                        }
                        BinOp::BitXor => {
                            self.emit(MachineInstruction::Xor {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_lo)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                            self.emit(MachineInstruction::Xor {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_hi)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_hi)),
                            });
                        }
                        _ => unreachable!(),
                    }
                    self.i128_pairs.insert(out_lo, out_hi);
                    return out_lo;
                }

                match op {
                    BinOp::Add => {
                        let l_ty = self.infer_expr_type(lhs);
                        let r_ty = self.infer_expr_type(rhs);
                        let l_is_str = matches!(l_ty, Some(HirType::String));
                        let r_is_str = matches!(r_ty, Some(HirType::String));
                        let is_num = |t: &Option<HirType>| {
                            matches!(
                                t,
                                Some(
                                    HirType::Int
                                        | HirType::I64
                                        | HirType::I32
                                        | HirType::I16
                                        | HirType::I8
                                        | HirType::U64
                                        | HirType::U32
                                        | HirType::U16
                                        | HirType::U8
                                        | HirType::Float
                                        | HirType::F64
                                        | HirType::F32
                                        | HirType::Bool
                                        | HirType::Char
                                )
                            )
                        };
                        // Field loads / untyped temps often have no HirType; the
                        // interpreter still concatenates when either side is a
                        // string. Prefer machine add when either side is a known
                        // numeric (so `i + 1` in untyped loops stays a raw int —
                        // boxing via aot_value_add broke `while (i < end)` after
                        // the first increment). Use dynamic add only when both
                        // sides are untyped (may be string or number at runtime).
                        if l_is_str || r_is_str {
                            let l_h = self.wrap_vreg_to_handle(lhs, l_reg);
                            let r_h = self.wrap_vreg_to_handle(rhs, r_reg);
                            self.emit_call_with_args("aot_string_concat_cstr", &[l_h, r_h]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                        } else if is_num(&l_ty) || is_num(&r_ty) {
                            self.emit_scalar_arith(BinOp::Add, (lhs, l_reg), (rhs, r_reg), out_reg);
                        } else {
                            let l_h = self.wrap_vreg_to_handle(lhs, l_reg);
                            let r_h = self.wrap_vreg_to_handle(rhs, r_reg);
                            self.emit_dynamic_arith(BinOp::Add, l_h, r_h, out_reg);
                        }
                    }
                    BinOp::Sub => {
                        let l_ty = self.infer_expr_type(lhs);
                        let r_ty = self.infer_expr_type(rhs);
                        let is_num = |t: &Option<HirType>| {
                            matches!(
                                t,
                                Some(
                                    HirType::Int
                                        | HirType::I64
                                        | HirType::I32
                                        | HirType::I16
                                        | HirType::I8
                                        | HirType::U64
                                        | HirType::U32
                                        | HirType::U16
                                        | HirType::U8
                                        | HirType::Float
                                        | HirType::F64
                                        | HirType::F32
                                        | HirType::Bool
                                        | HirType::Char
                                )
                            )
                        };
                        if is_num(&l_ty)
                            || is_num(&r_ty)
                            || !self
                                .target
                                .arch_descriptor()
                                .runtime_capabilities
                                .allocation
                        {
                            self.emit_scalar_arith(BinOp::Sub, (lhs, l_reg), (rhs, r_reg), out_reg);
                        } else {
                            let l_h = self.wrap_vreg_to_handle(lhs, l_reg);
                            let r_h = self.wrap_vreg_to_handle(rhs, r_reg);
                            self.emit_dynamic_arith(BinOp::Sub, l_h, r_h, out_reg);
                        }
                    }
                    BinOp::Mul => {
                        let l_ty = self.infer_expr_type(lhs);
                        let r_ty = self.infer_expr_type(rhs);
                        let is_num = |t: &Option<HirType>| {
                            matches!(
                                t,
                                Some(
                                    HirType::Int
                                        | HirType::I64
                                        | HirType::I32
                                        | HirType::I16
                                        | HirType::I8
                                        | HirType::U64
                                        | HirType::U32
                                        | HirType::U16
                                        | HirType::U8
                                        | HirType::Float
                                        | HirType::F64
                                        | HirType::F32
                                        | HirType::Bool
                                        | HirType::Char
                                )
                            )
                        };
                        if is_num(&l_ty)
                            || is_num(&r_ty)
                            || !self
                                .target
                                .arch_descriptor()
                                .runtime_capabilities
                                .allocation
                        {
                            self.emit_scalar_arith(BinOp::Mul, (lhs, l_reg), (rhs, r_reg), out_reg);
                        } else {
                            let l_h = self.wrap_vreg_to_handle(lhs, l_reg);
                            let r_h = self.wrap_vreg_to_handle(rhs, r_reg);
                            self.emit_dynamic_arith(BinOp::Mul, l_h, r_h, out_reg);
                        }
                    }
                    BinOp::Div | BinOp::Mod => {
                        self.emit_int_division(op.clone(), (lhs, l_reg), (rhs, r_reg), out_reg);
                    }
                    BinOp::BitAnd => {
                        self.emit(MachineInstruction::And {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                    }
                    BinOp::BitOr => {
                        self.emit(MachineInstruction::Or {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                    }
                    BinOp::BitXor => {
                        self.emit(MachineInstruction::Xor {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                    }
                    BinOp::ShiftLeft => {
                        self.emit(MachineInstruction::Shl {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                    }
                    BinOp::ShiftRight => {
                        // `>>` is arithmetic for signed (and untyped) values;
                        // only unsigned types take the logical form.
                        if self.is_expr_unsigned_int(lhs) {
                            self.emit(MachineInstruction::Shr {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                        } else {
                            self.emit(MachineInstruction::Sar {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                        }
                    }
                    BinOp::Eq | BinOp::StrictEq => {
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: ConditionCode::Equal,
                        });
                    }
                    BinOp::Ne | BinOp::StrictNe => {
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: ConditionCode::NotEqual,
                        });
                    }
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                        if self.compare_may_be_dynamic(lhs, rhs) =>
                    {
                        self.emit_dynamic_compare(*op, (lhs, l_reg), (rhs, r_reg), out_reg);
                    }
                    BinOp::Lt => {
                        let unsigned_cmp = (self.is_expr_unsigned_int(lhs)
                            && (self.is_expr_unsigned_int(rhs)
                                || matches!(&**rhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)))
                            || (self.is_expr_unsigned_int(rhs)
                                && (self.is_expr_unsigned_int(lhs)
                                    || matches!(&**lhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)));
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: if unsigned_cmp {
                                ConditionCode::Below
                            } else {
                                ConditionCode::LessThan
                            },
                        });
                    }
                    BinOp::Le => {
                        let unsigned_cmp = (self.is_expr_unsigned_int(lhs)
                            && (self.is_expr_unsigned_int(rhs)
                                || matches!(&**rhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)))
                            || (self.is_expr_unsigned_int(rhs)
                                && (self.is_expr_unsigned_int(lhs)
                                    || matches!(&**lhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)));
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: if unsigned_cmp {
                                ConditionCode::BelowOrEqual
                            } else {
                                ConditionCode::LessOrEqual
                            },
                        });
                    }
                    BinOp::Gt => {
                        let unsigned_cmp = (self.is_expr_unsigned_int(lhs)
                            && (self.is_expr_unsigned_int(rhs)
                                || matches!(&**rhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)))
                            || (self.is_expr_unsigned_int(rhs)
                                && (self.is_expr_unsigned_int(lhs)
                                    || matches!(&**lhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)));
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: if unsigned_cmp {
                                ConditionCode::Above
                            } else {
                                ConditionCode::GreaterThan
                            },
                        });
                    }
                    BinOp::Ge => {
                        let unsigned_cmp = (self.is_expr_unsigned_int(lhs)
                            && (self.is_expr_unsigned_int(rhs)
                                || matches!(&**rhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)))
                            || (self.is_expr_unsigned_int(rhs)
                                && (self.is_expr_unsigned_int(lhs)
                                    || matches!(&**lhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)));
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: if unsigned_cmp {
                                ConditionCode::AboveOrEqual
                            } else {
                                ConditionCode::GreaterOrEqual
                            },
                        });
                    }
                    BinOp::IntDiv => {
                        let unsigned_div = (self.is_expr_unsigned_int(lhs)
                            && (self.is_expr_unsigned_int(rhs)
                                || matches!(&**rhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)))
                            || (self.is_expr_unsigned_int(rhs)
                                && (self.is_expr_unsigned_int(lhs)
                                    || matches!(&**lhs, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0)));
                        self.emit_int_div_guard(l_reg, r_reg, rhs, unsigned_div);
                        if unsigned_div {
                            self.emit(MachineInstruction::UDiv {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                        } else {
                            self.emit(MachineInstruction::Div {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                        }
                    }
                    BinOp::In => {
                        // Build handles from the already-lowered operands
                        // (re-lowering would run side effects twice).
                        let l_h = self.wrap_vreg_to_handle(lhs, l_reg);
                        let r_h = self.wrap_vreg_to_handle(rhs, r_reg);
                        self.emit_call_with_args("aot_contains", &[r_h, l_h]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                    BinOp::NullCoalesce => {
                        let lhs_type = self.infer_expr_type(lhs);
                        if matches!(lhs_type.as_ref(), Some(HirType::Null)) {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                            });
                            return out_reg;
                        }
                        if lhs_type.as_ref().is_some_and(|ty| {
                            !matches!(ty, HirType::Any | HirType::Unknown | HirType::Null)
                        }) {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            });
                            return out_reg;
                        }

                        let null_lbl = self.fresh_label("coalesce_null");
                        let end_lbl = self.fresh_label("coalesce_end");
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                            rhs: MachineOperand::Immediate(0),
                        });
                        self.emit(MachineInstruction::BranchCc {
                            cc: ConditionCode::Equal,
                            target: null_lbl.clone(),
                        });

                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                        });
                        self.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });

                        let null_id = self.func.create_block(&null_lbl);
                        self.current_block_id = null_id;
                        let r_val = self.lower_expression(rhs);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(r_val)),
                        });

                        let end_id = self.func.create_block(&end_lbl);
                        self.current_block_id = end_id;
                    }
                    BinOp::Pow => {
                        // `**` previously fell into the catch-all and silently
                        // returned the left operand. Implement it for real:
                        // floats dispatch to aot_math_f64(op=pow), ints use a
                        // multiplication loop (negative exponents yield 0).
                        let l_is_fp = self.func.vreg_class(l_reg) == RegisterClass::Float;
                        let r_is_fp = self.func.vreg_class(r_reg) == RegisterClass::Float;
                        if l_is_fp || r_is_fp {
                            let x_fp = self.coerce_to_f64(l_reg);
                            let y_fp = self.coerce_to_f64(r_reg);
                            return self.emit_math_f64(16, x_fp, y_fp);
                        }

                        let zero_lbl = self.fresh_label("pow_zero");
                        let end_lbl = self.fresh_label("pow_end");
                        let loop_lbl = self.fresh_label("pow_loop");

                        let cnt_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(cnt_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(r_reg)),
                        });
                        // out_reg currently holds a copy of the base; use it
                        // as the accumulator, starting at 1.
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(1),
                        });
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(cnt_reg)),
                            rhs: MachineOperand::Immediate(0),
                        });
                        self.emit(MachineInstruction::BranchCc {
                            cc: ConditionCode::LessThan,
                            target: zero_lbl.clone(),
                        });

                        let loop_id = self.func.create_block(&loop_lbl);
                        self.current_block_id = loop_id;
                        self.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(cnt_reg)),
                            rhs: MachineOperand::Immediate(0),
                        });
                        self.emit(MachineInstruction::BranchCc {
                            cc: ConditionCode::LessOrEqual,
                            target: end_lbl.clone(),
                        });
                        self.emit(MachineInstruction::Mul {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(l_reg)),
                        });
                        self.emit(MachineInstruction::Sub {
                            dst: MachineOperand::Register(MachineRegister::Virtual(cnt_reg)),
                            src: MachineOperand::Immediate(1),
                        });
                        self.emit(MachineInstruction::Branch {
                            target: loop_lbl.clone(),
                        });

                        let zero_id = self.func.create_block(&zero_lbl);
                        self.current_block_id = zero_id;
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        self.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });

                        let end_id = self.func.create_block(&end_lbl);
                        self.current_block_id = end_id;
                    }
                    BinOp::Instanceof => unreachable!("instanceof returns before operand lowering"),
                    _ => {
                        // Unknown binary operator: fail loudly instead of
                        // silently returning the left operand.
                        self.unsupported(format!("binary operator `{:?}`", op));
                        self.emit_abort_with_msg("unsupported binary operator in native codegen");
                    }
                }
                out_reg
            }
            HirExpr::UnaryOp(UnaryOp::Neg, inner) if self.is_bigint_expr(inner) => {
                let zero = self.lower_to_handle(&HirExpr::Literal(HirLiteral::Int(0)));
                let value = self.lower_expression(inner);
                self.emit_call_with_args("aot_bigint_sub", &[zero, value]);
                let out_reg = self.func.alloc_vreg();
                let ret = self.return_reg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(ret)),
                });
                out_reg
            }
            HirExpr::UnaryOp(op, inner) => {
                let in_reg = self.lower_expression(inner);
                let is_fp = self.is_expr_float(inner, in_reg);

                if is_fp && matches!(op, UnaryOp::Neg) {
                    let is_single = self.is_expr_f32(inner);
                    let out_reg = self.func.alloc_fp_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Virtual(in_reg)),
                    });
                    self.emit(MachineInstruction::FNeg {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        size: if is_single { 4 } else { 8 },
                    });
                    return out_reg;
                }

                let out_reg = self.func.alloc_vreg();
                if self.has_legalized_32bit()
                    && self.func.vreg_width(in_reg, 2) == 4
                    && matches!(op, UnaryOp::Neg | UnaryOp::BitNot)
                {
                    self.func.set_vreg_width(out_reg, 4);
                }
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Virtual(in_reg)),
                });

                match op {
                    UnaryOp::Neg => {
                        let ty = self.int_result_type(inner, inner);
                        self.emit_int_neg(out_reg, &ty);
                    }
                    UnaryOp::Not => {
                        if self.func.vreg_class(in_reg) != RegisterClass::Float
                            && self.is_guaranteed_raw_scalar(inner)
                        {
                            self.emit(MachineInstruction::Compare {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(in_reg)),
                                rhs: MachineOperand::Immediate(0),
                            });
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                cc: ConditionCode::Equal,
                            });
                        } else {
                            // Operand may still be a boxed Bool/Null handle (field
                            // loads, untyped calls). Normalize through aot_to_bool
                            // before XOR so `!false` is never a tagged handle.
                            let handle = self.wrap_vreg_to_handle(inner, in_reg);
                            self.emit_call_with_args("aot_to_bool", &[handle]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            self.emit(MachineInstruction::Xor {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(1),
                            });
                        }
                    }
                    UnaryOp::BitNot => {
                        self.emit(MachineInstruction::Not {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        });
                    }
                    UnaryOp::Typeof => {
                        // When the operand is `arr[i]`, prefer the HIR type if
                        // it is a specific integer type (e.g. I32 for
                        // `[i32] readonly`) — it is more authoritative than the
                        // runtime concrete_type which may be inferred
                        // incorrectly. Otherwise (generic Int), use
                        // `aot_get_index` to obtain the runtime element type
                        // (e.g. u16 for `[255, 300, 1000][0]`).
                        if let HirExpr::Index(target, index) = &**inner {
                            let hir_ty = self.infer_expr_type(inner);
                            let is_specific_int = matches!(
                                hir_ty,
                                Some(
                                    HirType::I8
                                        | HirType::I16
                                        | HirType::I32
                                        | HirType::I64
                                        | HirType::U8
                                        | HirType::U16
                                        | HirType::U32
                                        | HirType::U64
                                )
                            );
                            if is_specific_int {
                                let value = self.lower_expression(inner);
                                let handle_reg = self.wrap_vreg_to_handle(inner, value);
                                self.emit_call_with_args("aot_typeof", &[handle_reg]);
                            } else {
                                let target_handle = self.lower_to_handle(target);
                                let index_handle = self.lower_to_handle(index);
                                self.emit_call_with_args(
                                    "aot_get_index",
                                    &[target_handle, index_handle],
                                );
                                self.emit_index_error_check();
                                let elem_reg = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        elem_reg,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Physical(
                                        PhysicalRegister(0),
                                    )),
                                });
                                self.emit_call_with_args("aot_typeof", &[elem_reg]);
                            }
                        } else {
                            let handle = self.lower_to_handle(inner);
                            self.emit_call_with_args("aot_typeof", &[handle]);
                        }
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                    }
                }
                out_reg
            }
            HirExpr::Call(callee, args, _) => {
                let out_reg = self.func.alloc_vreg();

                // Constructor chaining: `super(args)` inside a subclass ctor.
                if Self::is_super_expr(callee) {
                    if let Some(reg) = self.lower_super_call("__ctor__", args) {
                        return reg;
                    }
                    self.unsupported("`super(...)` outside a subclass constructor");
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    return out_reg;
                }

                if let HirExpr::MemberAccess(target, method_name) = &**callee {
                    if let HirExpr::LoadVar(name) = &**target {
                        let stdlib_alias_live = !self.local_vars.contains_key(name)
                            && !self.captured_vars.contains_key(name)
                            && !self.param_names.contains(name);
                        if stdlib_alias_live
                            && let Some(&stdlib_mod) = self.scope.stdlib_aliases.get(name)
                        {
                            // A direct native call spec is the canonical AOT path.  In
                            // particular, do not eagerly materialize the compiler-side
                            // NativeFn namespace for modules such as Math: its
                            // `adesh_std_*_module` bridge is available to the JIT, but is
                            // not part of the standalone `adesh-runtime` AOT ABI.  The
                            // old ordering emitted that bridge first and made otherwise
                            // supported calls fail during AOT stdlib dependency pruning.
                            if self.scope.enable_native_unwind
                                || self.scope.async_stdlib_aliases.contains(name)
                                || stdlib_module_init_symbol(stdlib_mod).is_none()
                            {
                                if let Some(spec) =
                                    self.resolve_stdlib_call_spec(stdlib_mod, method_name, args)
                                {
                                    return self.emit_stdlib_call(spec, args);
                                }
                            }
                            let prefer_spec = self.scope.async_stdlib_aliases.contains(name)
                                || stdlib_module_init_symbol(stdlib_mod).is_none();
                            if !(self.scope.enable_native_unwind
                                && aot_runtime_module_init_symbol(stdlib_mod).is_none())
                                && prefer_spec
                            {
                                if stdlib_module_init_symbol(stdlib_mod).is_some() {
                                    return self.emit_stdlib_ns_method_call(
                                        stdlib_mod,
                                        target,
                                        method_name,
                                        args,
                                    );
                                }
                            } else if !(self.scope.enable_native_unwind
                                && aot_runtime_module_init_symbol(stdlib_mod).is_none())
                                && stdlib_module_init_symbol(stdlib_mod).is_some()
                            {
                                return self.emit_stdlib_ns_method_call(
                                    stdlib_mod,
                                    target,
                                    method_name,
                                    args,
                                );
                            }
                            self.unsupported(format!(
                                "unknown function `{method_name}` on native standard library module `{name}`"
                            ));
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            return out_reg;
                        }
                        if name == "JSON" {
                            self.emit_call_with_args("adesh_std_json_module", &[]);
                            let target_handle = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(
                                    target_handle,
                                )),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            let handles = args
                                .iter()
                                .map(|a| self.lower_to_handle(a))
                                .collect::<Vec<_>>();
                            return self.emit_runtime_method_call_ex(
                                target_handle,
                                method_name,
                                &handles,
                                false,
                            );
                        }
                        let qualified = format!("{}::{}", name, method_name);
                        if self.variant_tags.contains_key(&qualified) {
                            let saved_non_esc = std::mem::take(&mut self.current_let_non_escaping);
                            let payload_reg = self.emit_enum_payload_handle(args);
                            self.current_let_non_escaping = saved_non_esc;
                            return self.emit_construct_enum(&qualified, payload_reg);
                        }
                    }
                }

                if let HirExpr::LoadVar(fn_name) = &**callee {
                    if let Some((stdlib_mod, method_name)) =
                        self.scope.stdlib_named_fns.get(fn_name).cloned()
                    {
                        if let Some(spec) =
                            self.resolve_stdlib_call_spec(stdlib_mod, &method_name, args)
                        {
                            return self.emit_stdlib_call(spec, args);
                        }
                        self.unsupported(format!("unknown standard library function `{fn_name}`"));
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    let is_shadowed_by_user = self.local_vars.contains_key(fn_name)
                        || self.captured_vars.contains_key(fn_name)
                        || self.global_for(fn_name).is_some()
                        || self.module.functions.iter().any(|f| f.name == *fn_name);
                    if !is_shadowed_by_user
                        && (self.scope.oop_named_members.contains_key(fn_name)
                            || self
                                .scope
                                .stdlib_aliases
                                .get(fn_name)
                                .and_then(|m| stdlib_module_init_symbol(*m))
                                .is_some())
                    {
                        let target_h = self.lower_to_handle(callee);
                        return self.emit_net_pack_and_call(
                            "adesh_std_net_invoke_callable",
                            target_h,
                            args,
                            true,
                        );
                    }
                    // Phase 18: `atomic_fetch_add(counter, n)` on an `atomic let`
                    // stack slot → MachineIR AtomicFetchAdd (`lock xadd`).
                    if fn_name == "atomic_fetch_add" {
                        if args.len() != 2 {
                            self.unsupported(format!(
                                "`atomic_fetch_add` expects (name, delta), got {} args",
                                args.len()
                            ));
                        }
                        let HirExpr::LoadVar(var_name) = &args[0] else {
                            self.unsupported(
                                "`atomic_fetch_add` first argument must be an atomic local name",
                            );
                            return out_reg;
                        };
                        if !self.atomic_locals.contains(var_name) {
                            self.unsupported(format!(
                                "`atomic_fetch_add` requires `atomic let {var_name}`"
                            ));
                        }
                        let Some(&(off, _)) = self.local_vars.get(var_name) else {
                            self.unsupported(format!(
                                "`atomic_fetch_add`: unknown local `{var_name}`"
                            ));
                            return out_reg;
                        };
                        let delta = self.lower_expression(&args[1]);
                        self.emit(MachineInstruction::AtomicFetchAdd {
                            dst: MachineOperand::StackSlot(off),
                            src: MachineOperand::Register(MachineRegister::Virtual(delta)),
                            size: 8,
                        });
                        self.emit(MachineInstruction::Barrier);
                        // Return the post-add memory value (Phase 2 e2e contract).
                        self.emit(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::StackSlot(off),
                            size: 8,
                        });
                        return out_reg;
                    }
                    if fn_name == "Date" {
                        let handles = args
                            .iter()
                            .map(|a| self.lower_to_handle(a))
                            .collect::<Vec<_>>();
                        let target = self.lower_to_handle(&HirExpr::Literal(HirLiteral::Null));
                        return self.emit_runtime_method_call(target, "__new_date", &handles);
                    }
                    if self.variant_tags.contains_key(fn_name) {
                        let saved_non_esc = std::mem::take(&mut self.current_let_non_escaping);
                        let payload_reg = self.emit_enum_payload_handle(args);
                        self.current_let_non_escaping = saved_non_esc;
                        return self.emit_construct_enum(fn_name, payload_reg);
                    }
                    // The parser desugars the `alloc`/`free` unary builtins
                    // into calls to `__alloc`/`__free`. Phase 19 routes them
                    // through the tracked-scope ABI so block/function exit
                    // reclaiming frees anything the RAII pass missed.
                    if fn_name == "__alloc" {
                        if args.len() != 1 {
                            self.unsupported(format!(
                                "`alloc` expects exactly 1 size argument, got {}",
                                args.len()
                            ));
                        }
                        let size_reg = self.lower_expression(&args[0]);
                        self.emit_tracked_alloc(size_reg);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "__free" {
                        if args.len() != 1 {
                            self.unsupported(format!(
                                "`free` expects exactly 1 pointer argument, got {}",
                                args.len()
                            ));
                        }
                        let ptr_reg = self.lower_expression(&args[0]);
                        self.emit_tracked_free(ptr_reg);
                        // Tracked free returns 0; keep a deterministic value.
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    // Runtime introspection used by the Phase 19 leak suite
                    // and by programs that need to assert scope safety.
                    if fn_name == "__live_handles" {
                        if !args.is_empty() {
                            self.unsupported(format!(
                                "`__live_handles` expects 0 arguments, got {}",
                                args.len()
                            ));
                        }
                        self.emit_call_with_args("aot_live_handles", &[]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "__validate_ptr" {
                        if args.len() != 1 {
                            self.unsupported(format!(
                                "`__validate_ptr` expects exactly 1 pointer argument, got {}",
                                args.len()
                            ));
                        }
                        let ptr_reg = self.lower_expression(&args[0]);
                        let meta = self.emit_imm_vreg(0);
                        self.emit_call_with_args("adesh_rt_validate_ptr", &[ptr_reg, meta]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    // --------------------------------------------------------
                    // __array_init / __array_repeat / __array_init_raw
                    //   Desugared from `let a: [T; expr]` and `[elem; count]`
                    //   syntax in the parser.  Both map to the same runtime
                    //   function: aot_array_init(elem_handle, count) -> handle.
                    // --------------------------------------------------------
                    if matches!(
                        fn_name.as_str(),
                        "__array_init" | "__array_repeat" | "__array_init_raw"
                    ) {
                        // args[0] = element value, args[1] = count
                        let (elem_handle, count_reg) = if args.len() >= 2 {
                            let elem_h = self.lower_to_handle(&args[0]);
                            let cnt_r = self.lower_expression(&args[1]);
                            (elem_h, cnt_r)
                        } else if args.len() == 1 {
                            // Degenerate: element only, treat count as 0.
                            let elem_h = self.lower_to_handle(&args[0]);
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            (elem_h, zero_reg)
                        } else {
                            // No args: return empty-array handle (null = 0).
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            return out_reg;
                        };
                        self.emit_call_with_args("aot_array_init", &[elem_handle, count_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if (fn_name == "Error" || fn_name == "error") && !args.is_empty() {
                        let msg_handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_make_error", &[msg_handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "Promise" && args.len() == 1 {
                        // Promise(executor) → ready async future (Adesh await ABI).
                        let cb = self.lower_expression(&args[0]);
                        self.emit_call_with_args("aot_promise_from_executor", &[cb]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "assert" && !args.is_empty() {
                        let cond_handle = self.lower_to_handle(&args[0]);
                        let msg_handle = if args.len() > 1 {
                            self.lower_to_handle(&args[1])
                        } else {
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            zero_reg
                        };
                        self.emit_call_with_args("aot_assert", &[cond_handle, msg_handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    if fn_name == "assert_eq" && args.len() >= 2 {
                        let l_handle = self.lower_to_handle(&args[0]);
                        let r_handle = self.lower_to_handle(&args[1]);
                        let msg_handle = if args.len() > 2 {
                            self.lower_to_handle(&args[2])
                        } else {
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            zero_reg
                        };
                        self.emit_call_with_args(
                            "aot_assert_eq",
                            &[l_handle, r_handle, msg_handle],
                        );
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    if fn_name == "assert_ne" && args.len() >= 2 {
                        let l_handle = self.lower_to_handle(&args[0]);
                        let r_handle = self.lower_to_handle(&args[1]);
                        let msg_handle = if args.len() > 2 {
                            self.lower_to_handle(&args[2])
                        } else {
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            zero_reg
                        };
                        self.emit_call_with_args(
                            "aot_assert_ne",
                            &[l_handle, r_handle, msg_handle],
                        );
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                    if fn_name == "hasKey" || fn_name == "containsKey" {
                        if args.len() >= 2 {
                            let obj_h = self.lower_to_handle(&args[0]);
                            let key_h = self.lower_to_handle(&args[1]);
                            self.emit_call_with_args("aot_contains", &[obj_h, key_h]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                        }
                        return out_reg;
                    }
                    if (fn_name == "sizeof" || fn_name == "sizeOf") && !args.is_empty() {
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_sizeof", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if (fn_name == "typeof" || fn_name == "type" || fn_name == "typeOf")
                        && !args.is_empty()
                    {
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_typeof", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "makeSet" || fn_name == "make_set" || fn_name == "Set" {
                        if args.is_empty() {
                            // Empty Set() — allocate via empty SetLiteral path.
                            let empty = self.lower_expression(&HirExpr::SetLiteral(Vec::new()));
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(empty)),
                            });
                            return out_reg;
                        }
                        if args.len() == 1 {
                            let handle = self.lower_to_handle(&args[0]);
                            self.emit_call_with_args("aot_make_set_from", &[handle]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out_reg;
                        }
                    }
                    if matches!(
                        fn_name.as_str(),
                        "Dict" | "dict" | "Map" | "map" | "makeDict" | "make_dict" | "Object"
                    ) {
                        if args.is_empty() {
                            self.emit_call_with_args("aot_make_dict", &[]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out_reg;
                        }
                        if args.len() == 1 {
                            // Dict(existing) — treat as object/dict handle pass-through.
                            let handle = self.lower_to_handle(&args[0]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(handle)),
                            });
                            return out_reg;
                        }
                    }
                    if matches!(
                        fn_name.as_str(),
                        "Array" | "array" | "List" | "list" | "array_from" | "make_array"
                    ) {
                        if args.is_empty() {
                            let empty = self.lower_expression(&HirExpr::ArrayLiteral(Vec::new()));
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(empty)),
                            });
                            return out_reg;
                        }
                        if args.len() == 1 {
                            // Array([...]) — keep the array handle (interpreter
                            // Array constructor wraps/returns the list).
                            let handle = self.lower_to_handle(&args[0]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(handle)),
                            });
                            return out_reg;
                        }
                    }
                    if (fn_name == "len" || fn_name == "length") && !args.is_empty() {
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_len", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if matches!(fn_name.as_str(), "first" | "last") && args.len() == 1 {
                        let handle = self.lower_to_handle(&args[0]);
                        let helper = if fn_name == "first" {
                            "aot_first"
                        } else {
                            "aot_last"
                        };
                        self.emit_call_with_args(helper, &[handle]);
                        // aot_first/last return boxed handles; unbox scalars.
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        self.emit_call_with_args("aot_unbox", &[out_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    // Free-function array ops return a *new* handle (no receiver
                    // mutation). Method form `arr.push(x)` still mutates in place.
                    if matches!(fn_name.as_str(), "push" | "append") && args.len() == 2 {
                        let arr = self.lower_to_handle(&args[0]);
                        let val = match self.array_elem_type(&args[0]) {
                            Some(ty) => self.lower_element(&args[1], &ty),
                            None => self.lower_to_handle(&args[1]),
                        };
                        self.emit_call_with_args("aot_push", &[arr, val]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "pop" && args.len() == 1 {
                        let arr = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_pop", &[arr]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "extend" && args.len() == 2 {
                        let arr = self.lower_to_handle(&args[0]);
                        let other = self.lower_to_handle(&args[1]);
                        self.emit_call_with_args("aot_extend", &[arr, other]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "insert" && args.len() == 3 {
                        let arr = self.lower_to_handle(&args[0]);
                        let idx = self.lower_to_handle(&args[1]);
                        let val = self.lower_to_handle(&args[2]);
                        self.emit_call_with_args("aot_insert", &[arr, idx, val]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "remove" && args.len() == 2 {
                        let arr = self.lower_to_handle(&args[0]);
                        let idx = self.lower_to_handle(&args[1]);
                        self.emit_call_with_args("aot_remove", &[arr, idx]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "reverse" && args.len() == 1 {
                        let val = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_reverse", &[val]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if matches!(
                        fn_name.as_str(),
                        "int"
                            | "i64"
                            | "i32"
                            | "i16"
                            | "i8"
                            | "u64"
                            | "u32"
                            | "u16"
                            | "u8"
                            | "BigInt"
                            | "bigint"
                    ) && !args.is_empty()
                    {
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_to_int", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if matches!(
                        fn_name.as_str(),
                        "float" | "f64" | "f32" | "number" | "Number"
                    ) && !args.is_empty()
                    {
                        // `aot_to_float` returns f64 in the first FP return
                        // register (XMM0), not in RAX.
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_to_float", &[handle]);
                        let fp_reg = self.func.alloc_fp_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(fp_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister::xmm(0),
                            )),
                        });
                        return fp_reg;
                    }
                    if matches!(fn_name.as_str(), "str" | "string" | "String") && !args.is_empty() {
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_value_to_string_cstr", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "concat" || fn_name == "str_concat" {
                        if args.is_empty() {
                            let str_idx = self.module.add_string("");
                            let sym_name = format!("__str_{}", str_idx);
                            let str_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                                src: MachineOperand::Symbol(sym_name),
                            });
                            return str_reg;
                        } else if args.len() == 1 {
                            let h = self.lower_to_handle(&args[0]);
                            self.emit_call_with_args("aot_value_to_string_cstr", &[h]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            return out_reg;
                        } else {
                            let mut cur_h = self.lower_to_handle(&args[0]);
                            for arg in &args[1..] {
                                let next_h = self.lower_to_handle(arg);
                                self.emit_call_with_args(
                                    "aot_string_concat_cstr",
                                    &[cur_h, next_h],
                                );
                                let next_cur = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        next_cur,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Physical(
                                        PhysicalRegister(0),
                                    )),
                                });
                                cur_h = next_cur;
                            }
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(cur_h)),
                            });
                            return out_reg;
                        }
                    }
                    if matches!(fn_name.as_str(), "bool" | "Boolean") && !args.is_empty() {
                        let handle = self.lower_to_handle(&args[0]);
                        self.emit_call_with_args("aot_to_bool", &[handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "input" {
                        let prompt_handle = if !args.is_empty() {
                            self.lower_to_handle(&args[0])
                        } else {
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            zero_reg
                        };
                        self.emit_call_with_args("aot_input", &[prompt_handle]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "clock" {
                        // `aot_clock` returns epoch seconds as f64 in XMM0.
                        // (The external msvcrt `clock` used previously returns
                        // process CPU time as an integer in RAX — different
                        // semantics entirely.)
                        self.emit_call_with_args("aot_clock", &[]);
                        let fp_reg = self.func.alloc_fp_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(fp_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister::xmm(0),
                            )),
                        });
                        return fp_reg;
                    }
                    if matches!(
                        fn_name.as_str(),
                        "sin"
                            | "cos"
                            | "tan"
                            | "asin"
                            | "acos"
                            | "atan"
                            | "sqrt"
                            | "exp"
                            | "log"
                            | "log10"
                            | "fabs"
                            | "floor"
                            | "ceil"
                            | "round"
                    ) && args.len() == 1
                    {
                        // Runtime f64 math dispatcher: aot_math_f64(op, x, y) -> f64.
                        let op_code = match fn_name.as_str() {
                            "sin" => 1,
                            "cos" => 2,
                            "tan" => 3,
                            "asin" => 4,
                            "acos" => 5,
                            "atan" => 6,
                            "sqrt" => 7,
                            "exp" => 8,
                            "log" => 9,
                            "log10" => 10,
                            "fabs" => 11,
                            "floor" => 12,
                            "ceil" => 13,
                            _ => 14, // round
                        };
                        let x_reg = self.lower_expression(&args[0]);
                        let x_fp = self.coerce_to_f64(x_reg);
                        let y_fp = self.func.alloc_fp_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(y_fp)),
                            src: MachineOperand::FloatImmediate(0.0),
                        });
                        return self.emit_math_f64(op_code, x_fp, y_fp);
                    }
                    if fn_name == "pow" && args.len() == 2 {
                        let op_code = 16; // pow
                        let x_reg = self.lower_expression(&args[0]);
                        let y_reg = self.lower_expression(&args[1]);
                        let x_fp = self.coerce_to_f64(x_reg);
                        let y_fp = self.coerce_to_f64(y_reg);
                        return self.emit_math_f64(op_code, x_fp, y_fp);
                    }
                    if fn_name == "range" && (args.len() == 1 || args.len() == 2) {
                        // `range(n)` / `range(start, end)` calls materialize an
                        // exclusive integer array via the runtime, matching the
                        // interpreter builtin. (The `a..b` operator syntax goes
                        // through `HirExpr::Range` instead.)
                        let zero_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        let (s_reg, e_reg) = if args.len() == 1 {
                            (zero_reg, self.lower_expression(&args[0]))
                        } else {
                            (
                                self.lower_expression(&args[0]),
                                self.lower_expression(&args[1]),
                            )
                        };
                        let inc_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(inc_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        self.emit_call_with_args("aot_make_range", &[s_reg, e_reg, inc_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        return out_reg;
                    }
                    if fn_name == "print" || fn_name == "println" {
                        if args.is_empty() {
                            self.emit_call_with_args("aot_print_newline", &[]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            return out_reg;
                        }

                        // Check if single string without options
                        if args.len() == 1 {
                            if let HirExpr::Literal(HirLiteral::String(s)) = &args[0] {
                                let str_idx = self.module.add_string(s);
                                let sym_name = format!("__str_{}", str_idx);
                                let str_reg = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        str_reg,
                                    )),
                                    src: MachineOperand::Symbol(sym_name),
                                });
                                let nl_reg = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(nl_reg)),
                                    src: MachineOperand::Immediate(1),
                                });
                                // Lean literal path: raw OS write, no handle
                                // creation and no Rust formatting machinery.
                                self.emit_call_with_args("aot_print_cstr", &[str_reg, nl_reg]);
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(0),
                                });
                                return out_reg;
                            }
                        }

                        // Simple literals, booleans, numbers, and typed strings
                        // use the compact native-output ABI. The string helper
                        // accepts both C-string pointers and runtime handles.
                        let has_opts = matches!(args.last(), Some(HirExpr::ObjectLiteral(_)));
                        let can_print_without_handles = !has_opts
                            && args.iter().all(|arg| {
                                if matches!(arg, HirExpr::Literal(HirLiteral::String(_))) {
                                    return true;
                                }
                                matches!(
                                    self.infer_expr_type(arg),
                                    Some(
                                        HirType::Int
                                            | HirType::I64
                                            | HirType::I32
                                            | HirType::I16
                                            | HirType::I8
                                            | HirType::U64
                                            | HirType::U32
                                            | HirType::U16
                                            | HirType::U8
                                            | HirType::Float
                                            | HirType::F64
                                            | HirType::F32
                                            | HirType::Bool
                                            | HirType::Char
                                            | HirType::String
                                            | HirType::Null
                                    )
                                )
                            });
                        if can_print_without_handles {
                            let mut printable_args = Vec::with_capacity(args.len());
                            for arg in args {
                                if let HirExpr::Literal(HirLiteral::String(text)) = arg {
                                    let string_index = self.module.add_string(text);
                                    let string_reg = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            string_reg,
                                        )),
                                        src: MachineOperand::Symbol(format!(
                                            "__str_{string_index}"
                                        )),
                                    });
                                    printable_args.push(("aot_print_cstr", string_reg));
                                } else {
                                    let ty = self.infer_expr_type(arg);
                                    let mut value_reg = self.lower_expression(arg);
                                    let print_fn = match ty {
                                        Some(HirType::Bool) => "aot_print_bool",
                                        Some(HirType::F32) => "aot_print_f32",
                                        Some(HirType::Float | HirType::F64)
                                            if self.target.architecture == Architecture::X86 =>
                                        {
                                            if self.is_expr_f32(arg) {
                                                "aot_print_f32"
                                            } else {
                                                "aot_print_f64_narrow"
                                            }
                                        }
                                        Some(HirType::Float | HirType::F64) => "aot_print_f64",
                                        _ if self.func.vreg_class(value_reg)
                                            == RegisterClass::Float =>
                                        {
                                            if self.target.architecture == Architecture::X86 {
                                                if self.is_expr_f32(arg) {
                                                    "aot_print_f32"
                                                } else {
                                                    "aot_print_f64_narrow"
                                                }
                                            } else {
                                                "aot_print_f64"
                                            }
                                        }
                                        Some(
                                            HirType::String
                                            | HirType::Any
                                            | HirType::Array(_, crate::ir::hir::ArrayKind::Dynamic)
                                            | HirType::Dict(..)
                                            | HirType::Set(..),
                                        ) => "aot_print_string",
                                        Some(HirType::I32) if self.has_legalized_32bit() => {
                                            "aot_print_i32"
                                        }
                                        Some(HirType::U32) if self.has_legalized_32bit() => {
                                            "aot_print_u32"
                                        }
                                        Some(
                                            HirType::U64
                                            | HirType::U32
                                            | HirType::U16
                                            | HirType::U8,
                                        ) => "aot_print_u64",
                                        Some(HirType::Null) => "aot_print_null",
                                        _ if self.has_legalized_32bit()
                                            && self.func.vreg_width(value_reg, 2) == 4 =>
                                        {
                                            "aot_print_i32"
                                        }
                                        _ if self.is_word32_target() => "aot_print_i32_narrow",
                                        _ => "aot_print_i64",
                                    };
                                    // Float print helpers take SysV XMM args; Index
                                    // unbox leaves IEEE bits in a GPR — bitcast.
                                    if matches!(
                                        print_fn,
                                        "aot_print_f32" | "aot_print_f64" | "aot_print_f64_narrow"
                                    ) {
                                        value_reg = self.bitcast_gpr_bits_to_fp(value_reg);
                                    }
                                    printable_args.push((print_fn, value_reg));
                                }
                            }

                            let no_newline = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(no_newline)),
                                src: MachineOperand::Immediate(0),
                            });
                            for (index, (print_fn, value_reg)) in printable_args.iter().enumerate()
                            {
                                if index != 0 {
                                    self.emit_call_with_args("aot_print_space", &[]);
                                }
                                if *print_fn == "aot_print_null" {
                                    self.emit_call_with_args(print_fn, &[no_newline]);
                                } else {
                                    self.emit_call_with_args(print_fn, &[*value_reg, no_newline]);
                                }
                            }
                            self.emit_call_with_args("aot_print_newline", &[]);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            return out_reg;
                        }

                        // General printing with options / multiple arguments
                        let mut arg_handles = Vec::new();
                        for arg in args {
                            let h = self.lower_to_handle(arg);
                            arg_handles.push(h);
                        }

                        let count = arg_handles.len() as i32;
                        let size = count.max(1) * 8;
                        let slot = self.alloc_stack_slot(size);
                        let base_off = -(slot + size);
                        let fp_reg = self.frame_pointer_reg();

                        for (i, h) in arg_handles.iter().enumerate() {
                            let off = base_off + (i as i32 * 8);
                            self.emit(MachineInstruction::Store {
                                dst: MachineOperand::Memory {
                                    base: MachineRegister::Physical(fp_reg),
                                    offset: off,
                                    index: None,
                                },
                                src: MachineOperand::Register(MachineRegister::Virtual(*h)),
                                size: 8,
                            });
                        }

                        let ptr_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                        });
                        self.emit(MachineInstruction::Sub {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ptr_reg)),
                            src: MachineOperand::Immediate((slot + size) as i64),
                        });

                        let count_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(count_reg)),
                            src: MachineOperand::Immediate(count as i64),
                        });

                        let has_opts = matches!(args.last(), Some(HirExpr::ObjectLiteral(_)));
                        let opts_reg = if has_opts {
                            *arg_handles.last().unwrap()
                        } else {
                            let zero_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            zero_reg
                        };

                        self.emit_call_with_args(
                            "aot_print_with_options",
                            &[ptr_reg, count_reg, opts_reg],
                        );

                        // NOTE: `aot_print_with_options` already ends output with
                        // a newline (matching interpreter `print` semantics), so
                        // `println` must NOT add a second one (it used to emit
                        // a double newline through this path).

                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        return out_reg;
                    }
                }

                // Free functions registered in create_stdlib() (path_sep, envGet,
                // io_stdout_write, args, argc, …) — used heavily by inlined
                // .adesh stdlibs. Module-level `let args = Env.arguments()`
                // must NOT suppress this path (that emitted Symbol("args") →
                // UnresolvedSymbol). Locals / captures / Function-typed
                // bindings still take the value-call path below.
                if let HirExpr::LoadVar(fn_name) = &**callee {
                    let is_value_or_fn = self.fn_signatures.contains_key(fn_name)
                        || self.rest_functions.contains_key(fn_name)
                        || self.local_vars.contains_key(fn_name)
                        || self.captured_vars.contains_key(fn_name)
                        || self.param_names.contains(fn_name)
                        || self.module.functions.iter().any(|f| f.name == *fn_name)
                        || matches!(self.var_type(fn_name), Some(HirType::Function(..)));
                    if !is_value_or_fn {
                        return self.emit_stdlib_builtin_call(fn_name, args);
                    }
                }

                // General function call (direct or indirect)
                let ret_ty_opt = if let HirExpr::LoadVar(fn_name) = &**callee {
                    self.fn_signatures
                        .get(fn_name)
                        .and_then(|(_, ret)| ret.clone())
                } else {
                    None
                };
                // Phase 18 POD Class returns use real Struct ABI classification
                // (≤16-byte INTEGER pair vs HiddenSret), not Pointer.
                let (ret_abi, pod_ret_layout) =
                    if let Some(HirType::Class(sname)) = ret_ty_opt.as_ref() {
                        if let Some(layout) = self.pod_layouts.get(sname) {
                            (pod_layout_to_abi(layout), Some(layout.clone()))
                        } else {
                            (hir_type_to_abi_type(ret_ty_opt.as_ref()), None)
                        }
                    } else {
                        (hir_type_to_abi_type(ret_ty_opt.as_ref()), None)
                    };
                let ret_loc = self.call_conv.classify_return_location(&ret_abi);
                let is_sret = matches!(ret_loc, ReturnLocation::HiddenSret(_));

                let mut arg_regs = Vec::new();
                let mut arc_temp_args: Vec<VirtualRegister> = Vec::new();
                let mut sret_ptr_reg: Option<VirtualRegister> = None;
                // AAPCS64 puts the sret pointer in X8 (not an arg GPR); SysV
                // uses RDI (first integer arg). Track indirect placement.
                let mut sret_indirect: Option<(VirtualRegister, PhysicalRegister)> = None;
                if is_sret {
                    let buf_size = ret_abi.size_in_bytes().max(8) as i32;
                    let sret_slot = self.alloc_stack_slot(buf_size);
                    let ptr = self.func.alloc_vreg();
                    let fp_reg = self.frame_pointer_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ptr)),
                        src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                    });
                    self.emit(MachineInstruction::Sub {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ptr)),
                        src: MachineOperand::Immediate((sret_slot + buf_size) as i64),
                    });
                    if let ReturnLocation::HiddenSret(phys) = ret_loc {
                        let first_arg = self.call_conv.arg_registers().first().copied();
                        if first_arg.is_none() || Some(phys) == first_arg {
                            arg_regs.push(ptr);
                        } else {
                            sret_indirect = Some((ptr, phys));
                        }
                    }
                    sret_ptr_reg = Some(ptr);
                }

                // Rest-parameter callee: fixed args first, then pack all
                // remaining arguments into a rest array passed as the final
                // argument (matching the interpreter's rest-binding
                // semantics). The array is always passed, even when empty,
                // so the callee reads a valid handle.
                let rest_fixed: Option<usize> = match &**callee {
                    HirExpr::LoadVar(target_sym) => self.rest_functions.get(target_sym).copied(),
                    _ => None,
                };

                match rest_fixed {
                    Some(fixed) => {
                        let has_spread = args.iter().any(|a| matches!(a, HirExpr::Spread(_)));
                        if has_spread {
                            // A spread supplies a runtime-count element list:
                            // flatten ALL arguments into one array first
                            // (aot_make_array_spread), then read the fixed
                            // parameters out by index and slice the tail as
                            // the rest array.
                            let mut handles = Vec::new();
                            let mut spread_flags = Vec::new();
                            for arg in args.iter() {
                                match arg {
                                    HirExpr::Spread(inner) => {
                                        spread_flags.push(true);
                                        handles.push(self.lower_to_handle(inner));
                                    }
                                    _ => {
                                        spread_flags.push(false);
                                        handles.push(self.lower_to_handle(arg));
                                    }
                                }
                            }
                            let flat = self.pack_handles_into_array(&handles, &spread_flags);
                            for i in 0..fixed {
                                let idx_reg = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        idx_reg,
                                    )),
                                    src: MachineOperand::Immediate(i as i64),
                                });
                                self.emit_call_with_args("aot_get_index", &[flat, idx_reg]);
                                self.emit_index_error_check();
                                let out_reg = self.func.alloc_vreg();
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Physical(
                                        PhysicalRegister(0),
                                    )),
                                });
                                arg_regs.push(out_reg);
                            }
                            let start_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(start_reg)),
                                src: MachineOperand::Immediate(fixed as i64),
                            });
                            let end_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(end_reg)),
                                src: MachineOperand::Immediate(i64::MAX),
                            });
                            self.emit_call_with_args(
                                "aot_slice_array",
                                &[flat, start_reg, end_reg],
                            );
                            let rest_reg = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(rest_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(
                                    PhysicalRegister(0),
                                )),
                            });
                            arg_regs.push(rest_reg);
                        } else {
                            let callee_param_tys = match &**callee {
                                HirExpr::LoadVar(name) => self
                                    .fn_signatures
                                    .get(name)
                                    .map(|(params, _)| params.clone()),
                                _ => None,
                            };
                            for (arg_idx, arg) in args.iter().take(fixed).enumerate() {
                                let r =
                                    if matches!(self.infer_expr_type(arg), Some(HirType::String)) {
                                        self.lower_to_handle(arg)
                                    } else {
                                        self.lower_expression(arg)
                                    };
                                let r = match callee_param_tys.as_ref() {
                                    Some(params) => {
                                        self.coerce_argument(arg, r, params.get(arg_idx))
                                    }
                                    None => r,
                                };
                                let r = if matches!(
                                    self.infer_expr_type(arg),
                                    Some(HirType::Shared(_))
                                ) {
                                    self.emit_call_with_args("adesh_rt_arc_clone", &[r]);
                                    let cloned = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            cloned,
                                        )),
                                        src: MachineOperand::Register(MachineRegister::Physical(
                                            PhysicalRegister(0),
                                        )),
                                    });
                                    arc_temp_args.push(cloned);
                                    cloned
                                } else {
                                    r
                                };
                                arg_regs.push(r);
                            }
                            let mut handles = Vec::new();
                            let mut spread_flags = Vec::new();
                            for arg in args.iter().skip(fixed) {
                                match arg {
                                    HirExpr::Spread(inner) => {
                                        spread_flags.push(true);
                                        handles.push(self.lower_to_handle(inner));
                                    }
                                    _ => {
                                        spread_flags.push(false);
                                        handles.push(self.lower_to_handle(arg));
                                    }
                                }
                            }
                            let rest_reg = self.pack_handles_into_array(&handles, &spread_flags);
                            arg_regs.push(rest_reg);
                        }
                    }
                    None => {
                        // Phase 18: `extern` callees marshal by declared C types.
                        let (foreign_params, is_variadic) = match &**callee {
                            HirExpr::LoadVar(name) => (
                                self.foreign_param_types.get(name).cloned(),
                                self.foreign_variadic.contains(name),
                            ),
                            _ => (None, false),
                        };
                        if let Some(param_tys) = foreign_params {
                            if is_variadic {
                                if args.len() < param_tys.len() {
                                    self.unsupported(&format!(
                                        "variadic foreign call expects at least {} argument(s), got {}",
                                        param_tys.len(),
                                        args.len()
                                    ));
                                }
                                for (arg, pty) in args.iter().zip(param_tys.iter()) {
                                    arg_regs.push(self.lower_foreign_arg(arg, pty));
                                }
                                for arg in args.iter().skip(param_tys.len()) {
                                    arg_regs.push(self.lower_foreign_variadic_arg(arg));
                                }
                            } else {
                                if args.len() != param_tys.len() {
                                    self.unsupported(&format!(
                                        "foreign call expects {} argument(s), got {}",
                                        param_tys.len(),
                                        args.len()
                                    ));
                                }
                                for (arg, pty) in args.iter().zip(param_tys.iter()) {
                                    arg_regs.push(self.lower_foreign_arg(arg, pty));
                                }
                            }
                        } else {
                            let callee_param_tys = if let HirExpr::LoadVar(fn_name) = &**callee {
                                self.fn_signatures
                                    .get(fn_name)
                                    .map(|(params, _)| params.clone())
                            } else {
                                None
                            };
                            for (arg_idx, arg) in args.iter().enumerate() {
                                let r =
                                    if matches!(self.infer_expr_type(arg), Some(HirType::String)) {
                                        self.lower_to_handle(arg)
                                    } else {
                                        self.lower_expression(arg)
                                    };
                                let r = match callee_param_tys.as_ref() {
                                    Some(params) => {
                                        self.coerce_argument(arg, r, params.get(arg_idx))
                                    }
                                    None => r,
                                };
                                let r = if self.has_legalized_32bit() {
                                    let p_ty =
                                        callee_param_tys.as_ref().and_then(|ps| ps.get(arg_idx));
                                    let arg_ty = self
                                        .normalize_target_int_type(arg, self.infer_expr_type(arg));
                                    self.widen_to_32_if_needed(r, arg_ty.as_ref(), p_ty)
                                } else {
                                    r
                                };
                                let r = if matches!(
                                    self.infer_expr_type(arg),
                                    Some(HirType::Shared(_))
                                ) {
                                    self.emit_call_with_args("adesh_rt_arc_clone", &[r]);
                                    let cloned = self.func.alloc_vreg();
                                    self.emit(MachineInstruction::Move {
                                        dst: MachineOperand::Register(MachineRegister::Virtual(
                                            cloned,
                                        )),
                                        src: MachineOperand::Register(MachineRegister::Physical(
                                            PhysicalRegister(0),
                                        )),
                                    });
                                    arc_temp_args.push(cloned);
                                    cloned
                                } else {
                                    r
                                };
                                arg_regs.push(r);
                            }
                        }
                    }
                }

                // AArch64 / other ABIs: place sret pointer in the dedicated
                // register (e.g. X8) after normal arg GPRs are assigned.
                if let Some((ptr, phys)) = sret_indirect {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Physical(phys)),
                        src: MachineOperand::Register(MachineRegister::Virtual(ptr)),
                    });
                }

                let callee_pops = if is_sret {
                    match self.target.architecture {
                        Architecture::X86 => 4,
                        Architecture::I8086 | Architecture::Embedded(EmbeddedArchitecture::Avr) => {
                            2
                        }
                        Architecture::Dsp56000 => 1,
                        _ => 0,
                    }
                } else {
                    0
                };
                if let HirExpr::LoadVar(target_sym) = &**callee {
                    // Indirect when the callee is a local / parameter / capture
                    // (higher-order `f(x)` / nested `g(x)`). Only fall back to a
                    // direct symbol call for known module functions.
                    let is_value_callee = self.local_vars.contains_key(target_sym)
                        || self.captured_vars.contains_key(target_sym)
                        || self.param_names.contains(target_sym)
                        || matches!(self.var_type(target_sym), Some(HirType::Function(..)));
                    if is_value_callee {
                        // First-class callables may be Promise resolve/reject
                        // Function handles or native closure fat pointers.
                        // `aot_call_indirect` takes integer words. Float
                        // arguments live in FP registers, so pass the boxed
                        // handle the native closure callbacks already use;
                        // a raw FP vreg would otherwise land in XMM and the
                        // callee would read an unset integer register.
                        let callee_reg = self.lower_expression(callee);
                        let mut call_args = Vec::with_capacity(arg_regs.len());
                        for (arg, reg) in args.iter().zip(arg_regs.iter()) {
                            let word = if self.func.vreg_class(*reg) == RegisterClass::Float
                                || is_float_type(self.infer_expr_type(arg).as_ref())
                            {
                                self.wrap_vreg_to_handle(arg, *reg)
                            } else {
                                *reg
                            };
                            call_args.push(word);
                        }
                        while call_args.len() < 3 {
                            let z = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(z)),
                                src: MachineOperand::Immediate(0),
                            });
                            call_args.push(z);
                        }
                        let argc_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(argc_reg)),
                            src: MachineOperand::Immediate(args.len().min(3) as i64),
                        });
                        self.emit_call_with_args(
                            "aot_call_indirect",
                            &[
                                callee_reg,
                                call_args[0],
                                call_args[1],
                                call_args[2],
                                argc_reg,
                            ],
                        );
                        self.emit_index_error_check();
                    } else {
                        self.emit_call_with_args_and_pops(target_sym, &arg_regs, callee_pops);
                    }
                } else {
                    let callee_reg = self.lower_expression(callee);
                    self.emit_indirect_call_with_args(callee_reg, &arg_regs);
                }

                let is_ret_fp = if is_sret {
                    false
                } else {
                    is_float_type(ret_ty_opt.as_ref())
                };

                // Phase 18: memory-class / sret POD return — the callee wrote
                // into the buffer we passed; return that pointer for field loads.
                if let (Some(ptr), Some(_layout)) = (sret_ptr_reg, pod_ret_layout.as_ref()) {
                    return ptr;
                }

                // Phase 18: ≤16-byte SysV INTEGER:INTEGER POD returns
                // (e.g. libc `lldiv_t`) arrive in RAX:RDX. Spill both
                // eightbytes to a stack buffer and return a pointer so
                // member access can load by field offset.
                if let Some(layout) = pod_ret_layout.as_ref() {
                    if layout.size_bits > 64 && layout.size_bits <= 128 {
                        let bytes = ((layout.size_bits + 7) / 8) as i32;
                        let slot = self.alloc_stack_slot(bytes);
                        let base_off = -(slot + bytes);
                        let lo = self.return_reg();
                        // SysV second INTEGER return is RDX (phys 2);
                        // AAPCS64 uses X1 (phys 1).
                        let hi = match self.target.architecture {
                            Architecture::AArch64 => PhysicalRegister(1),  // X1
                            Architecture::RiscV64 => PhysicalRegister(11), // a1
                            _ => PhysicalRegister(2),                      // RDX
                        };
                        self.emit(MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(base_off),
                            src: MachineOperand::Register(MachineRegister::Physical(lo)),
                            size: 8,
                        });
                        self.emit(MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(base_off + 8),
                            src: MachineOperand::Register(MachineRegister::Physical(hi)),
                            size: 8,
                        });
                        let ptr = self.func.alloc_vreg();
                        let fp_reg = self.frame_pointer_reg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ptr)),
                            src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                        });
                        self.emit(MachineInstruction::Add {
                            dst: MachineOperand::Register(MachineRegister::Virtual(ptr)),
                            src: MachineOperand::Immediate(base_off as i64),
                        });
                        return ptr;
                    }
                }

                let out_reg = if is_ret_fp {
                    self.func.alloc_fp_vreg()
                } else {
                    let r = self.func.alloc_vreg();
                    if self.has_legalized_32bit()
                        && matches!(ret_ty_opt, Some(HirType::I32 | HirType::U32))
                    {
                        self.func.set_vreg_width(r, 4);
                    }
                    r
                };

                let ret_phys = if is_ret_fp {
                    self.fp_return_reg()
                } else {
                    self.return_reg()
                };

                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                });

                // Shared arg clones are transferred to the callee. The callee
                // drops Shared parameters on normal return and in EH cleanup
                // pads. Dropping them here after the call would race with that
                // model and — worse — never run when the callee throws, which
                // previously leaked strong refs across Win64 SEH unwind.
                let _transferred_shared_args = arc_temp_args;

                out_reg
            }
            HirExpr::Match(target, arms) => {
                let target_reg = self.lower_expression(target);
                let match_end_lbl = self.fresh_label("match_end");
                let out_reg = self.func.alloc_vreg();

                if let Some((cases, default_arm)) = int_switch_plan(arms) {
                    let terminated = self
                        .func
                        .blocks
                        .get(self.current_block_id as usize)
                        .and_then(|b| b.instructions.last())
                        .is_some_and(|i| {
                            matches!(
                                i,
                                MachineInstruction::Return | MachineInstruction::Branch { .. }
                            )
                        });
                    if !terminated {
                        self.lower_int_switch_match(
                            target_reg,
                            arms,
                            &cases,
                            default_arm,
                            out_reg,
                            &match_end_lbl,
                        );
                        return out_reg;
                    }
                }

                // Record typed scalar scrutinees so literal patterns can use a
                // raw Compare (no `aot_make_*` / `aot_value_eq`). Only box when
                // a string/float literal needs value equality against a typed
                // scalar that would otherwise be ambiguous with handle ids.
                let prev_match_handle = self.match_scrutinee_handle.take();
                let prev_match_enum = self.match_scrutinee_enum.take();
                self.match_scrutinee_enum = match self.infer_expr_type(target) {
                    Some(HirType::Instance(en) | HirType::Class(en)) => Some(en),
                    _ => None,
                };
                let has_literal_pattern = arms.iter().any(|(p, _)| pattern_has_literal(p));
                let scrut_is_typed_scalar = matches!(
                    self.infer_expr_type(target),
                    Some(
                        HirType::Int
                            | HirType::Bool
                            | HirType::Char
                            | HirType::I8
                            | HirType::I16
                            | HirType::I32
                            | HirType::I64
                            | HirType::U8
                            | HirType::U16
                            | HirType::U32
                            | HirType::U64
                            | HirType::F32
                            | HirType::Float
                            | HirType::F64
                    )
                );
                let needs_value_eq_box = arms.iter().any(|(p, _)| {
                    fn lit_needs_box(p: &HirPattern) -> bool {
                        match p {
                            HirPattern::Literal(
                                HirLiteral::String(_)
                                | HirLiteral::Float(_)
                                | HirLiteral::F64(_)
                                | HirLiteral::F32(_),
                            ) => true,
                            HirPattern::Or(a, b) => lit_needs_box(a) || lit_needs_box(b),
                            HirPattern::EnumVariant(_, subs) => subs.iter().any(lit_needs_box),
                            _ => false,
                        }
                    }
                    lit_needs_box(p)
                });
                if has_literal_pattern && scrut_is_typed_scalar {
                    if needs_value_eq_box
                        && self
                            .target
                            .arch_descriptor()
                            .runtime_capabilities
                            .allocation
                    {
                        let handle = self.wrap_vreg_to_handle(target, target_reg);
                        self.match_scrutinee_handle = Some((target_reg, handle));
                    } else {
                        // Sentinel: same raw reg twice marks a typed scalar
                        // without allocating a boxed handle.
                        self.match_scrutinee_handle = Some((target_reg, target_reg));
                    }
                }

                let prev_arm_handle = self.match_scrutinee_handle;
                let prev_arm_enum = self.match_scrutinee_enum.clone();
                for (pattern, arm_expr) in arms {
                    let arm_body_lbl = self.fresh_label("match_body");
                    let next_arm_lbl = self.fresh_label("match_next");

                    self.lower_pattern_check(&target_reg, pattern, &arm_body_lbl, &next_arm_lbl);

                    let body_id = self.func.create_block(&arm_body_lbl);
                    self.current_block_id = body_id;
                    self.bind_pattern_variables(pattern, target_reg);
                    let arm_res = self.lower_expression(arm_expr);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Virtual(arm_res)),
                    });
                    self.emit(MachineInstruction::Branch {
                        target: match_end_lbl.clone(),
                    });

                    let next_id = self.func.create_block(&next_arm_lbl);
                    self.current_block_id = next_id;
                    // Arm bodies may contain nested matches that replace the
                    // handle; re-establish ours for the remaining arms.
                    self.match_scrutinee_handle = prev_arm_handle;
                    self.match_scrutinee_enum = prev_arm_enum.clone();
                }
                self.match_scrutinee_handle = prev_match_handle;
                self.match_scrutinee_enum = prev_match_enum;

                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(0),
                });

                let end_id = self.func.create_block(&match_end_lbl);
                self.current_block_id = end_id;

                out_reg
            }
            HirExpr::DictLiteral(entries) => {
                let dict_handle = self.func.alloc_vreg();
                self.emit_call_with_args("aot_make_dict", &[]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dict_handle)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                for (k, v) in entries {
                    let k_h = self.lower_to_handle(k);
                    let v_h = self.lower_to_handle(v);
                    self.emit_call_with_args("aot_set_index", &[dict_handle, k_h, v_h]);
                }
                dict_handle
            }
            HirExpr::NewInstance(cls_name, args) => {
                // `new IO.MemoryWriter()` → construct bare `MemoryWriter` (HIR
                // class / ctor names from the inlined IO.adesh module).
                let cls_name = self.resolve_instance_class_name(cls_name);
                let cls_name = cls_name.as_str();
                if cls_name == "Date" {
                    let handles = args
                        .iter()
                        .map(|a| self.lower_to_handle(a))
                        .collect::<Vec<_>>();
                    let target = self.lower_to_handle(&HirExpr::Literal(HirLiteral::Null));
                    return self.emit_runtime_method_call(target, "__new_date", &handles);
                }
                // `new Enum.Variant(...)` → same object shape as `Enum.Variant(...)`.
                let enum_key = if self.variant_tags.contains_key(cls_name) {
                    Some(cls_name.to_string())
                } else if let Some((e, v)) = cls_name.split_once('.') {
                    let qualified = format!("{e}::{v}");
                    if self.variant_tags.contains_key(&qualified) {
                        Some(qualified)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(key) = enum_key {
                    let saved_non_esc = std::mem::take(&mut self.current_let_non_escaping);
                    let payload = self.emit_enum_payload_handle(args);
                    self.current_let_non_escaping = saved_non_esc;
                    return self.emit_construct_enum(&key, payload);
                }
                let has_user_class = self.scope.class_parents.contains_key(cls_name)
                    || self.scope.class_fields.contains_key(cls_name)
                    || self.module.functions.iter().any(|f| {
                        f.name == format!("{cls_name}_init")
                            || f.name == format!("{cls_name}_constructor")
                            || f.name == format!("{cls_name}___ctor__")
                            || f.name == format!("{cls_name}_{cls_name}")
                    });
                if !has_user_class && is_builtin_net_or_url_class(cls_name) {
                    let str_reg = self.lower_literal(&HirLiteral::String(cls_name.to_string()));
                    let cls_handle = self.func.alloc_vreg();
                    self.emit_call_with_args("aot_make_string", &[str_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(cls_handle)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return self.emit_net_pack_and_call(
                        "adesh_std_net_construct",
                        cls_handle,
                        args,
                        false,
                    );
                }
                let zero_vreg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(zero_vreg)),
                    src: MachineOperand::Immediate(0),
                });
                let obj_handle = self.func.alloc_vreg();
                self.emit_call_with_args("aot_make_object", &[zero_vreg, zero_vreg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(obj_handle)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                let cls_reg = self.lower_literal(&HirLiteral::String(cls_name.to_string()));
                self.emit_call_with_args("aot_set_class_tag", &[obj_handle, cls_reg]);
                // Keep the in-construction handle in an owned slot so a native
                // unwind out of field defaults or the constructor still destroys
                // the initialized prefix exactly once.
                let ctor_slot_size =
                    self.local_slot_size(Some(&HirType::Instance(cls_name.to_string())));
                let ctor_slot = {
                    let slot = self.alloc_stack_slot(ctor_slot_size);
                    -(slot + ctor_slot_size)
                };
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(ctor_slot),
                    src: MachineOperand::Register(MachineRegister::Virtual(obj_handle)),
                });
                let ctor_guard = format!("__ctor_guard_{ctor_slot}");
                self.declare_local(
                    &ctor_guard,
                    ctor_slot,
                    Some(HirType::Instance(cls_name.to_string())),
                );
                // Apply class field defaults before the constructor body runs,
                // matching interpreter ClassDecl field initialization.
                if let Some(fields) = self.scope.class_fields.get(cls_name).cloned() {
                    for (fname, init) in fields {
                        // Fields without an initializer stay uninitialized and
                        // must not be destroyed if construction fails.
                        let Some(init_expr) = init else {
                            continue;
                        };
                        let val_handle = self.lower_to_handle(&init_expr);
                        let str_idx = self.module.add_string(&fname);
                        let sym_name = format!("__str_{}", str_idx);
                        let str_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                            src: MachineOperand::Symbol(sym_name),
                        });
                        self.emit_call_with_args(
                            "aot_set_field_str",
                            &[obj_handle, str_reg, val_handle],
                        );
                    }
                }
                let values = self.lower_arguments(args);
                let ctor_candidates = [
                    format!("{}_{}", cls_name, "__ctor__"),
                    format!("{}_constructor", cls_name),
                    format!("{}_{}", cls_name, cls_name),
                    format!("{}_init", cls_name),
                ];
                let found_ctor = ctor_candidates
                    .iter()
                    .find(|c| {
                        self.module.functions.iter().any(|f| &f.name == *c)
                            || self.fn_signatures.contains_key(*c)
                    })
                    .cloned();
                if let Some(ref ctor) = found_ctor {
                    let mut arg_regs = vec![obj_handle];
                    arg_regs.extend(self.coerce_arguments(ctor, args, &values));
                    self.emit_call_with_args(ctor, &arg_regs);
                    self.emit_call_with_args("aot_abort_class_if_exception", &[obj_handle]);
                } else {
                    self.emit_call_with_args("aot_finish_class_object", &[obj_handle]);
                }
                // Ownership transfers to the caller. Clear the guard so scope
                // exit and later landing pads do not destroy the instance again.
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(ctor_slot),
                    src: MachineOperand::Immediate(0),
                });
                obj_handle
            }
            HirExpr::Range(start, end, inclusive) => {
                let s_reg = self.lower_expression(start);
                let e_reg = self.lower_expression(end);
                let inc_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(inc_reg)),
                    src: MachineOperand::Immediate(if *inclusive { 1 } else { 0 }),
                });
                let out_reg = self.func.alloc_vreg();
                self.emit_call_with_args("aot_make_range", &[s_reg, e_reg, inc_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::Borrow(inner, _) | HirExpr::BorrowImmut(inner) | HirExpr::BorrowMut(inner) => {
                let out_reg = self.func.alloc_vreg();
                let fp_reg = self.frame_pointer_reg();
                if let HirExpr::LoadVar(name) = &**inner {
                    let slot_opt = self.local_vars.get(name).map(|(s, _)| *s);
                    if let Some(slot) = slot_opt {
                        if self.is_avr() {
                            self.emit(MachineInstruction::Custom {
                                name: "avr_lea_slot".to_string(),
                                operands: vec![
                                    MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                    MachineOperand::StackSlot(slot),
                                ],
                            });
                        } else if self.is_dsp56000() {
                            self.emit(MachineInstruction::Custom {
                                name: "dsp56k_lea_slot".to_string(),
                                operands: vec![
                                    MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                    MachineOperand::StackSlot(slot),
                                ],
                            });
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                            });
                            self.emit(MachineInstruction::Add {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(slot as i64),
                            });
                        }
                        return out_reg;
                    }
                    if let Some((sym, _, is_tls)) = self.global_for(name) {
                        return self.emit_global_addr(&sym, is_tls);
                    }
                }
                let val_reg = self.lower_expression(inner);
                let word_bytes =
                    if self.has_legalized_32bit() && self.func.vreg_width(val_reg, 2) == 4 {
                        if self.is_dsp56000() { 2 } else { 4 }
                    } else {
                        self.scalar_slot_size()
                    };
                let slot = self.alloc_stack_slot(word_bytes);
                let off = -(slot + word_bytes);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(off),
                    src: MachineOperand::Register(MachineRegister::Virtual(val_reg)),
                });
                if self.is_avr() {
                    self.emit(MachineInstruction::Custom {
                        name: "avr_lea_slot".to_string(),
                        operands: vec![
                            MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            MachineOperand::StackSlot(off),
                        ],
                    });
                } else if self.is_dsp56000() {
                    self.emit(MachineInstruction::Custom {
                        name: "dsp56k_lea_slot".to_string(),
                        operands: vec![
                            MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            MachineOperand::StackSlot(off),
                        ],
                    });
                } else {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(fp_reg)),
                    });
                    self.emit(MachineInstruction::Add {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(off as i64),
                    });
                }
                out_reg
            }
            HirExpr::Deref(inner) => {
                let ptr_reg = self.lower_expression(inner);
                let out_reg = self.func.alloc_vreg();
                let word_bytes = if self.has_legalized_32bit()
                    && matches!(
                        self.infer_expr_type(expr),
                        Some(HirType::I32 | HirType::U32)
                    ) {
                    self.func.set_vreg_width(out_reg, 4);
                    4
                } else {
                    self.scalar_slot_size() as u8
                };
                self.emit(MachineInstruction::Load {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Memory {
                        base: MachineRegister::Virtual(ptr_reg),
                        offset: 0,
                        index: None,
                    },
                    size: word_bytes,
                });
                out_reg
            }
            HirExpr::Alloc(_ty, size_expr) => {
                // Dynamic allocations retain the tracked heap path. Fixed
                // literal allocations can use the stack when the enclosing
                // binding has a complete non-escape proof.
                if self.current_let_non_escaping
                    && let Some(size) = fixed_allocation_size(size_expr)
                    && size <= 4096
                {
                    self.emit_stack_alloc(size)
                } else {
                    let size_reg = self.lower_expression(size_expr);
                    self.emit_tracked_alloc(size_reg);
                    let out_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    out_reg
                }
            }
            HirExpr::Free(ptr_expr) => {
                let ptr_reg = self.lower_expression(ptr_expr);
                let out_reg = self.func.alloc_vreg();
                self.emit_tracked_free(ptr_reg);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(0),
                });
                out_reg
            }
            HirExpr::Cast(inner, target_ty) => {
                let inner_reg = self.lower_expression(inner);
                let inner_is_fp = self.is_expr_float(inner, inner_reg);
                let inner_is_f32 = self.is_expr_f32(inner);
                if self.target.architecture == Architecture::X86
                    && (matches!(target_ty, HirType::F32) || inner_is_f32)
                {
                    self.unsupported(
                        "32-bit float (`f32`) casts on i686 (only `f64` is supported)",
                    );
                }
                if self.target.architecture == Architecture::X86
                    && matches!(target_ty, HirType::I64 | HirType::U64)
                {
                    self.unsupported("64-bit integer (`i64`/`u64`) casts on i686");
                }
                if self.target.architecture == Architecture::I8086
                    && matches!(target_ty, HirType::I64 | HirType::U64)
                {
                    self.unsupported("64-bit integer (`i64`/`u64`) casts on 16-bit i8086");
                }
                if (self.is_avr() || self.is_dsp56000())
                    && matches!(target_ty, HirType::I64 | HirType::U64)
                {
                    self.unsupported("64-bit integer casts on low-width target");
                }

                match target_ty {
                    HirType::Float | HirType::F64 => {
                        let out_reg = self.func.alloc_fp_vreg();
                        if inner_is_fp {
                            if inner_is_f32 {
                                self.emit(MachineInstruction::FCvtFloatToFloat {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Virtual(
                                        inner_reg,
                                    )),
                                    to_f64: true,
                                });
                            } else {
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Virtual(
                                        inner_reg,
                                    )),
                                });
                            }
                        } else {
                            let is_signed = self.is_expr_signed_int(inner);
                            self.emit(MachineInstruction::FCvtIntToFloat {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: true,
                                is_signed,
                            });
                        }
                        out_reg
                    }
                    HirType::F32 => {
                        let out_reg = self.func.alloc_fp_vreg();
                        if inner_is_fp {
                            if !inner_is_f32 {
                                self.emit(MachineInstruction::FCvtFloatToFloat {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Virtual(
                                        inner_reg,
                                    )),
                                    to_f64: false,
                                });
                            } else {
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Register(MachineRegister::Virtual(
                                        inner_reg,
                                    )),
                                });
                            }
                        } else {
                            let is_signed = self.is_expr_signed_int(inner);
                            self.emit(MachineInstruction::FCvtIntToFloat {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: false,
                                is_signed,
                            });
                        }
                        out_reg
                    }
                    HirType::I64 | HirType::Int => {
                        let out_reg = self.func.alloc_vreg();
                        if inner_is_fp {
                            let nan_lbl = self.fresh_label("f2i_nan");
                            let done_lbl = self.fresh_label("f2i_done");
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                size: if inner_is_f32 { 4 } else { 8 },
                            });
                            self.emit(MachineInstruction::BranchCc {
                                cc: ConditionCode::Parity,
                                target: nan_lbl.clone(),
                            });
                            self.emit(MachineInstruction::FCvtFloatToInt {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: !inner_is_f32,
                                is_signed: true,
                            });
                            self.emit(MachineInstruction::Branch {
                                target: done_lbl.clone(),
                            });
                            let nan_blk = self.func.create_block(&nan_lbl);
                            self.current_block_id = nan_blk;
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            self.emit(MachineInstruction::Branch {
                                target: done_lbl.clone(),
                            });
                            let done_blk = self.func.create_block(&done_lbl);
                            self.current_block_id = done_blk;
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                            });
                        }
                        out_reg
                    }
                    HirType::U64 => {
                        let out_reg = self.func.alloc_vreg();
                        if inner_is_fp {
                            let nan_lbl = self.fresh_label("f2u_nan");
                            let done_lbl = self.fresh_label("f2u_done");
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                size: if inner_is_f32 { 4 } else { 8 },
                            });
                            self.emit(MachineInstruction::BranchCc {
                                cc: ConditionCode::Parity,
                                target: nan_lbl.clone(),
                            });
                            self.emit(MachineInstruction::FCvtFloatToInt {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: !inner_is_f32,
                                is_signed: false,
                            });
                            self.emit(MachineInstruction::Branch {
                                target: done_lbl.clone(),
                            });
                            let nan_blk = self.func.create_block(&nan_lbl);
                            self.current_block_id = nan_blk;
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            self.emit(MachineInstruction::Branch {
                                target: done_lbl.clone(),
                            });
                            let done_blk = self.func.create_block(&done_lbl);
                            self.current_block_id = done_blk;
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                            });
                        }
                        out_reg
                    }
                    HirType::I32 | HirType::U32 => {
                        if self.has_legalized_32bit() && !inner_is_fp {
                            let src_ty =
                                self.normalize_target_int_type(inner, self.infer_expr_type(inner));
                            return self.widen_to_32_if_needed(
                                inner_reg,
                                src_ty.as_ref(),
                                Some(target_ty),
                            );
                        }
                        let out_reg = self.func.alloc_vreg();
                        if inner_is_fp {
                            let nan_lbl = self.fresh_label("f2i32_nan");
                            let done_lbl = self.fresh_label("f2i32_done");
                            self.emit(MachineInstruction::FCmp {
                                lhs: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                rhs: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                size: if inner_is_f32 { 4 } else { 8 },
                            });
                            self.emit(MachineInstruction::BranchCc {
                                cc: ConditionCode::Parity,
                                target: nan_lbl.clone(),
                            });
                            self.emit(MachineInstruction::FCvtFloatToInt {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: !inner_is_f32,
                                is_signed: matches!(target_ty, HirType::I32),
                            });
                            self.emit(MachineInstruction::Branch {
                                target: done_lbl.clone(),
                            });
                            let nan_blk = self.func.create_block(&nan_lbl);
                            self.current_block_id = nan_blk;
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Immediate(0),
                            });
                            self.emit(MachineInstruction::Branch {
                                target: done_lbl.clone(),
                            });
                            let done_blk = self.func.create_block(&done_lbl);
                            self.current_block_id = done_blk;
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                            });
                        }
                        self.emit(MachineInstruction::And {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0xFFFFFFFF),
                        });
                        if matches!(target_ty, HirType::I32) {
                            let width =
                                i64::from(self.target.arch_descriptor().register_width_bits);
                            if width > 32 {
                                let shift = width - 32;
                                self.emit(MachineInstruction::Shl {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(shift),
                                });
                                self.emit(MachineInstruction::Sar {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(shift),
                                });
                            }
                        }
                        out_reg
                    }
                    HirType::I16 | HirType::U16 => {
                        let out_reg = self.func.alloc_vreg();
                        if inner_is_fp {
                            self.emit(MachineInstruction::FCvtFloatToInt {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: !inner_is_f32,
                                is_signed: matches!(target_ty, HirType::I16),
                            });
                        } else if self.has_legalized_32bit()
                            && self.func.vreg_width(inner_reg, 2) == 4
                        {
                            self.emit(MachineInstruction::Custom {
                                name: "truncate_32_to_16".to_string(),
                                operands: vec![
                                    MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                    MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                ],
                            });
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                            });
                        }
                        self.emit(MachineInstruction::And {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0xFFFF),
                        });
                        if matches!(target_ty, HirType::I16) {
                            let width =
                                i64::from(self.target.arch_descriptor().register_width_bits);
                            if width > 16 {
                                let shift = width - 16;
                                self.emit(MachineInstruction::Shl {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(shift),
                                });
                                self.emit(MachineInstruction::Sar {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(shift),
                                });
                            }
                        }
                        out_reg
                    }
                    HirType::I8 | HirType::U8 => {
                        let out_reg = self.func.alloc_vreg();
                        if inner_is_fp {
                            self.emit(MachineInstruction::FCvtFloatToInt {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                is_f64: !inner_is_f32,
                                is_signed: matches!(target_ty, HirType::I8),
                            });
                        } else if self.has_legalized_32bit()
                            && self.func.vreg_width(inner_reg, 2) == 4
                        {
                            self.emit(MachineInstruction::Custom {
                                name: "truncate_32_to_16".to_string(),
                                operands: vec![
                                    MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                    MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                                ],
                            });
                        } else {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                            });
                        }
                        self.emit(MachineInstruction::And {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0xFF),
                        });
                        if matches!(target_ty, HirType::I8) {
                            let width =
                                i64::from(self.target.arch_descriptor().register_width_bits);
                            if width > 8 {
                                let shift = width - 8;
                                self.emit(MachineInstruction::Shl {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(shift),
                                });
                                self.emit(MachineInstruction::Sar {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                    src: MachineOperand::Immediate(shift),
                                });
                            }
                        }
                        out_reg
                    }
                    HirType::String => {
                        let out_reg = self.func.alloc_vreg();
                        let h = self.lower_to_handle(inner);
                        self.emit_call_with_args("aot_to_string", &[h]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        out_reg
                    }
                    HirType::Bool => {
                        let out_reg = self.func.alloc_vreg();
                        self.emit_truthiness_test(inner, inner_reg);
                        self.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            cc: ConditionCode::NotEqual,
                        });
                        if inner_is_fp {
                            // Ordered nonzero: NaN sets PF=1 (ZF=1, PF=1 on fucomip), so require !PF.
                            let not_parity = self.func.alloc_vreg();
                            self.emit(MachineInstruction::SetCc {
                                dst: MachineOperand::Register(MachineRegister::Virtual(not_parity)),
                                cc: ConditionCode::NotParity,
                            });
                            self.emit(MachineInstruction::And {
                                dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                                src: MachineOperand::Register(MachineRegister::Virtual(not_parity)),
                            });
                        }
                        out_reg
                    }
                    HirType::Char => {
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                        });
                        self.emit(MachineInstruction::And {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0x1FFFFF),
                        });
                        out_reg
                    }
                    HirType::Unknown => {
                        self.unsupported("cannot cast to unresolved `Unknown` type");
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Immediate(0),
                        });
                        out_reg
                    }
                    HirType::U128 | HirType::I128 => {
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                        });
                        let hi_reg = if let Some(&existing_hi) = self.i128_pairs.get(&inner_reg) {
                            existing_hi
                        } else {
                            let h = self.func.alloc_vreg();
                            if matches!(target_ty, HirType::I128) {
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                                    src: MachineOperand::Register(MachineRegister::Virtual(
                                        out_reg,
                                    )),
                                });
                                self.emit(MachineInstruction::Sar {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                                    src: MachineOperand::Immediate(63),
                                });
                            } else {
                                self.emit(MachineInstruction::Move {
                                    dst: MachineOperand::Register(MachineRegister::Virtual(h)),
                                    src: MachineOperand::Immediate(0),
                                });
                            }
                            h
                        };
                        self.i128_pairs.insert(out_reg, hi_reg);
                        out_reg
                    }
                    HirType::Any
                    | HirType::Null
                    | HirType::Object
                    | HirType::Class(_)
                    | HirType::Instance(_)
                    | HirType::Array(..)
                    | HirType::Dict(..)
                    | HirType::Set(..)
                    | HirType::Tuple(..)
                    | HirType::Function(..) => {
                        // Identity / bitcast for already-handle or register-
                        // width values. Ownership types are refused below.
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                        });
                        out_reg
                    }
                    HirType::Shared(_)
                    | HirType::Weak(_)
                    | HirType::Promise(_)
                    | HirType::Simd(..)
                    | HirType::Borrow(..)
                    | HirType::BorrowImmut(_)
                    | HirType::BorrowMut(_) => {
                        self.unsupported(format!(
                            "cast to `{}` (native backend requires share/downgrade/borrow \
                             operators instead of an unchecked bitcast)",
                            hir_variant_name(target_ty)
                        ));
                        let out_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(inner_reg)),
                        });
                        out_reg
                    }
                }
            }
            HirExpr::OptionalGet(target, field) => {
                let target_reg = self.lower_expression(target);
                let out_reg = self.func.alloc_vreg();
                let null_lbl = self.fresh_label("opt_null");
                let end_lbl = self.fresh_label("opt_end");

                self.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(target_reg)),
                    rhs: MachineOperand::Immediate(0),
                });
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::Equal,
                    target: null_lbl.clone(),
                });

                let str_idx = self.module.add_string(field);
                let sym_name = format!("__str_{}", str_idx);
                let str_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(str_reg)),
                    src: MachineOperand::Symbol(sym_name),
                });
                let target_handle = self.lower_to_handle(target);
                self.emit_call_with_args("aot_get_field_str", &[target_handle, str_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                self.emit(MachineInstruction::Branch {
                    target: end_lbl.clone(),
                });

                let null_id = self.func.create_block(&null_lbl);
                self.current_block_id = null_id;
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(0),
                });

                let end_id = self.func.create_block(&end_lbl);
                self.current_block_id = end_id;

                out_reg
            }
            HirExpr::Format(inner, spec) => {
                let h = self.lower_to_handle(inner);
                let out_reg = self.func.alloc_vreg();
                let spec_idx = self.module.add_string(spec);
                let sym_name = format!("__str_{}", spec_idx);
                let spec_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(spec_reg)),
                    src: MachineOperand::Symbol(sym_name),
                });
                self.emit_call_with_args("aot_format_value", &[h, spec_reg]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::This | HirExpr::Super => {
                let out_reg = self.func.alloc_vreg();
                if let Some((slot, _)) = self.local_vars.get("this").cloned() {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::StackSlot(slot),
                    });
                } else {
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                }
                out_reg
            }
            HirExpr::Share(inner) => {
                // `strong s2 = s1` lowers as `Share(s1)`. When the inner
                // expression is already a `Shared<T>`, retain it with
                // `adesh_rt_arc_clone` rather than double-boxing it via `arc_new`.
                if matches!(self.infer_expr_type(inner), Some(HirType::Shared(_))) {
                    let arc_reg = self.lower_expression(inner);
                    let out_reg = self.func.alloc_vreg();
                    self.emit_call_with_args("adesh_rt_arc_clone", &[arc_reg]);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(
                            0,
                        ))),
                    });
                    return out_reg;
                }
                // `share x = expr`: box the value into an ARC control block.
                let handle = self.lower_to_handle(inner);
                let out_reg = self.func.alloc_vreg();
                self.emit_call_with_args("adesh_rt_arc_new", &[handle]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::Downgrade(inner) => {
                let strong = self.lower_expression(inner);
                let out_reg = self.func.alloc_vreg();
                self.emit_call_with_args("adesh_rt_weak_new", &[strong]);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::Spread(inner) => {
                let handle = self.lower_to_handle(inner);
                self.emit_call_with_args("aot_spread", &[handle]);
                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::Move(inner) | HirExpr::NonNull(inner) => self.lower_expression(inner),
            HirExpr::Spawn(inner) => {
                if self.is_async_spawn_expr(inner) {
                    let fut_reg = self.lower_expression(inner);
                    self.emit_call_with_args("adesh_async_spawn", &[fut_reg]);
                    let out_reg = self.func.alloc_vreg();
                    let ret_phys = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                    });
                    return out_reg;
                }
                let (fn_reg, arg_reg) = if let HirExpr::Call(callee, args, _) = &**inner {
                    let f = match &**callee {
                        HirExpr::LoadVar(name) => {
                            let r = self.func.alloc_vreg();
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                                src: MachineOperand::Symbol(name.clone()),
                            });
                            r
                        }
                        other => self.lower_expression(other),
                    };
                    let a = if let Some(first_arg) = args.first() {
                        self.lower_expression(first_arg)
                    } else {
                        let r = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::Immediate(0),
                        });
                        r
                    };
                    (f, a)
                } else {
                    let f = self.lower_expression(inner);
                    let a = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(a)),
                        src: MachineOperand::Immediate(0),
                    });
                    (f, a)
                };

                self.emit_call_with_args("adesh_thread_spawn", &[fn_reg, arg_reg]);
                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                });
                out_reg
            }
            HirExpr::Await(inner) => {
                let is_thread_handle = match inner.as_ref() {
                    HirExpr::LoadVar(name) => self.thread_handles.contains(name),
                    HirExpr::Spawn(sp) => !self.is_async_spawn_expr(sp),
                    _ => false,
                };
                if is_thread_handle {
                    let handle_reg = self.lower_expression(inner);
                    self.emit_call_with_args("adesh_thread_join", &[handle_reg]);
                    let out_reg = self.func.alloc_vreg();
                    let ret_phys = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                    });
                    return out_reg;
                }

                // Native async future await inside a coroutine poll state machine.
                if let (Some(frame_slot), Some(waker_slot)) =
                    (self.coro_frame_slot, self.coro_waker_slot)
                {
                    use crate::backends::native::coroutine::{
                        CORO_OFF_CHILD_FUTURE, CORO_OFF_STATE, CORO_POLL_PANICKED,
                        CORO_POLL_PENDING, CORO_POLL_READY, CORO_STATE_CANCELLED,
                    };
                    let child_reg = self.lower_expression(inner);
                    let state_id = self.coro_next_state;
                    self.coro_next_state += 1;

                    let resume_lbl = format!("coro_resume_{state_id}");
                    let poll_lbl = format!("coro_poll_{state_id}");
                    let pending_lbl = format!("coro_pending_{state_id}");
                    let ready_lbl = format!("coro_ready_{state_id}");
                    self.coro_resume_targets
                        .push((state_id, resume_lbl.clone()));

                    let frame_ptr = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(frame_ptr)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(frame_ptr),
                            offset: CORO_OFF_CHILD_FUTURE,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(child_reg)),
                        size: 8,
                    });
                    let state_vreg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(state_vreg)),
                        src: MachineOperand::Immediate(state_id),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(frame_ptr),
                            offset: CORO_OFF_STATE,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(state_vreg)),
                        size: 8,
                    });
                    self.emit_coro_spill_live_locals(frame_ptr);
                    self.emit(MachineInstruction::Branch {
                        target: poll_lbl.clone(),
                    });

                    // Resume entry block: reload live locals from heap frame, then poll child.
                    let resume_id = self.func.create_block(&resume_lbl);
                    self.current_block_id = resume_id;
                    let r_frame = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(r_frame)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    self.emit_coro_reload_live_locals(r_frame);
                    self.emit(MachineInstruction::Branch {
                        target: poll_lbl.clone(),
                    });

                    // Poll child future block.
                    let poll_id = self.func.create_block(&poll_lbl);
                    self.current_block_id = poll_id;
                    let p_frame = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(p_frame)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    let p_child = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(p_child)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(p_frame),
                            offset: CORO_OFF_CHILD_FUTURE,
                            index: None,
                        },
                        size: 8,
                    });
                    let p_waker = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(p_waker)),
                        src: MachineOperand::StackSlot(waker_slot),
                    });
                    self.emit_call_with_args("adesh_async_future_poll", &[p_child, p_waker]);
                    let status_reg = self.func.alloc_vreg();
                    let ret_phys = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(status_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                    });
                    self.emit(MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(status_reg)),
                        rhs: MachineOperand::Immediate(CORO_POLL_READY),
                    });
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Equal,
                        target: ready_lbl.clone(),
                    });
                    self.emit(MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(status_reg)),
                        rhs: MachineOperand::Immediate(CORO_POLL_PENDING),
                    });
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::Equal,
                        target: pending_lbl.clone(),
                    });
                    // Child was cancelled or panicked: clear child slot, mark cancelled, run defers, propagate status.
                    let c_frame = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(c_frame)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    let zero_reg = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(c_frame),
                            offset: CORO_OFF_CHILD_FUTURE,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(zero_reg)),
                        size: 8,
                    });
                    let cancel_lbl = self.fresh_label("coro_child_cancel");
                    self.emit(MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(status_reg)),
                        rhs: MachineOperand::Immediate(CORO_POLL_PANICKED),
                    });
                    self.emit(MachineInstruction::BranchCc {
                        cc: ConditionCode::NotEqual,
                        target: cancel_lbl.clone(),
                    });
                    // A throwing child leaves the cooperative exception pending.
                    // Inside `try`, resume at the catch block; otherwise surface
                    // the panic after owned locals have been destroyed.
                    self.emit_try_exception_check();
                    self.emit_coro_panic_exit();

                    let cancel_id = self.func.create_block(&cancel_lbl);
                    self.current_block_id = cancel_id;
                    let cancel_frame = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(cancel_frame)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    let cancel_st = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(cancel_st)),
                        src: MachineOperand::Immediate(CORO_STATE_CANCELLED),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(cancel_frame),
                            offset: CORO_OFF_STATE,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(cancel_st)),
                        size: 8,
                    });
                    self.emit_defers_since(0);
                    let ret_phys_c = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Physical(ret_phys_c)),
                        src: MachineOperand::Register(MachineRegister::Virtual(status_reg)),
                    });
                    self.emit(MachineInstruction::Return);

                    // Pending block: return POLL_PENDING (frame state & locals already persisted).
                    let pending_id = self.func.create_block(&pending_lbl);
                    self.current_block_id = pending_id;
                    let ret_phys_p = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Physical(ret_phys_p)),
                        src: MachineOperand::Immediate(CORO_POLL_PENDING),
                    });
                    self.emit(MachineInstruction::Return);

                    // Ready block: take result, drop child future, clear child slot, continue!
                    let ready_id = self.func.create_block(&ready_lbl);
                    self.current_block_id = ready_id;
                    let ok_frame = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ok_frame)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    let ok_child = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ok_child)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(ok_frame),
                            offset: CORO_OFF_CHILD_FUTURE,
                            index: None,
                        },
                        size: 8,
                    });
                    self.emit_call_with_args("adesh_async_future_take_result", &[ok_child]);
                    let res_reg = self.func.alloc_vreg();
                    let ret_phys_r = self.return_reg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(res_reg)),
                        src: MachineOperand::Register(MachineRegister::Physical(ret_phys_r)),
                    });
                    let res_spill = self.alloc_stack_slot(8);
                    let res_spill_off = -(res_spill + 8);
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(res_spill_off),
                        src: MachineOperand::Register(MachineRegister::Virtual(res_reg)),
                    });
                    // Reload child handle from frame before dropping.
                    let ok_frame2 = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ok_frame2)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    let ok_child2 = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ok_child2)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(ok_frame2),
                            offset: CORO_OFF_CHILD_FUTURE,
                            index: None,
                        },
                        size: 8,
                    });
                    self.emit_call_with_args("adesh_async_future_drop", &[ok_child2]);
                    let ok_frame3 = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(ok_frame3)),
                        src: MachineOperand::StackSlot(frame_slot),
                    });
                    let zero_reg2 = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(zero_reg2)),
                        src: MachineOperand::Immediate(0),
                    });
                    self.emit(MachineInstruction::Store {
                        dst: MachineOperand::Memory {
                            base: MachineRegister::Virtual(ok_frame3),
                            offset: CORO_OFF_CHILD_FUTURE,
                            index: None,
                        },
                        src: MachineOperand::Register(MachineRegister::Virtual(zero_reg2)),
                        size: 8,
                    });
                    let final_res = self.func.alloc_vreg();
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(final_res)),
                        src: MachineOperand::StackSlot(res_spill_off),
                    });
                    return final_res;
                }

                // Sync context awaiting a spawned async join-future handle: block_on.
                let fut_reg = self.lower_expression(inner);
                self.emit_call_with_args("adesh_async_block_on", &[fut_reg]);
                let out_reg = self.func.alloc_vreg();
                let ret_phys = self.return_reg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
                });
                out_reg
            }
            HirExpr::AssignTuple(names, value) => {
                if let HirExpr::TupleLiteral(elements) = &**value {
                    let mut regs = Vec::new();
                    for elem in elements {
                        let r = self.lower_expression(elem);
                        regs.push((r, self.infer_expr_type(elem)));
                    }
                    let out_reg = self.func.alloc_vreg();
                    for (name, (r, ty)) in names.iter().zip(regs) {
                        if let Some((slot, existing_ty)) = self.local_vars.get(name).cloned() {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(slot),
                                src: MachineOperand::Register(MachineRegister::Virtual(r)),
                            });
                            self.local_vars
                                .insert(name.clone(), (slot, ty.or(existing_ty)));
                        } else {
                            let slot = self.alloc_stack_slot(8);
                            let off = -(slot + 8);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(off),
                                src: MachineOperand::Register(MachineRegister::Virtual(r)),
                            });
                            self.declare_local(name, off, ty);
                        }
                    }
                    self.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                        src: MachineOperand::Immediate(0),
                    });
                    out_reg
                } else {
                    let tup_handle = self.lower_to_handle(value);
                    for (i, name) in names.iter().enumerate() {
                        let idx_val_reg = self.func.alloc_vreg();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(idx_val_reg)),
                            src: MachineOperand::Immediate(i as i64),
                        });
                        let idx_handle = self.func.alloc_vreg();
                        self.emit_call_with_args(
                            self.signed_boxing_fn("aot_make_i64"),
                            &[idx_val_reg],
                        );
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(idx_handle)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        let elem_reg = self.func.alloc_vreg();
                        self.emit_call_with_args("aot_get_index", &[tup_handle, idx_handle]);
                        self.emit_index_error_check();
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        self.emit_call_with_args("aot_unbox", &[elem_reg]);
                        self.emit(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                            src: MachineOperand::Register(MachineRegister::Physical(
                                PhysicalRegister(0),
                            )),
                        });
                        if let Some((slot, existing_ty)) = self.local_vars.get(name).cloned() {
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(slot),
                                src: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                            });
                            self.local_vars.insert(name.clone(), (slot, existing_ty));
                        } else {
                            let slot = self.alloc_stack_slot(8);
                            let off = -(slot + 8);
                            self.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(off),
                                src: MachineOperand::Register(MachineRegister::Virtual(elem_reg)),
                            });
                            self.local_vars.insert(name.clone(), (off, None));
                        }
                    }
                    tup_handle
                }
            }
            _ => {
                self.unsupported(format!(
                    "expression `{}` is not supported by the native backend",
                    hir_variant_name(expr)
                ));
                let out_reg = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(out_reg)),
                    src: MachineOperand::Immediate(0),
                });
                out_reg
            }
        }
    }
}

/// Lower a single HirFunction into a NativeModule.
pub fn lower_hir_function(
    hir_func: &HirFunction,
    module: &mut NativeModule,
    target: &TargetDescriptor,
) -> Result<(), NativeLoweringError> {
    let diagnostics = Diagnostics::default();
    let mut sigs = HashMap::new();
    let param_tys = hir_func
        .params
        .iter()
        .map(|(_, ty, _)| ty.clone().unwrap_or(HirType::Int))
        .collect();
    sigs.insert(
        hir_func.name.clone(),
        (param_tys, hir_func.ret_type.clone()),
    );
    let variant_tags = default_variant_tags();
    lower_hir_function_with_signatures(
        hir_func,
        module,
        target,
        &sigs,
        &variant_tags,
        &diagnostics,
    );
    into_result(diagnostics, target)
}

fn into_result(
    diagnostics: Diagnostics,
    target: &TargetDescriptor,
) -> Result<(), NativeLoweringError> {
    let diagnostics = std::mem::take(&mut *diagnostics.borrow_mut());
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(NativeLoweringError {
            target: target.triple_string(),
            diagnostics,
        })
    }
}

pub fn lower_hir_function_with_signatures(
    hir_func: &HirFunction,
    module: &mut NativeModule,
    target: &TargetDescriptor,
    fn_signatures: &HashMap<String, (Vec<HirType>, Option<HirType>)>,
    variant_tags: &HashMap<String, (i64, bool)>,
    diagnostics: &Diagnostics,
) {
    lower_hir_function_inner(
        hir_func,
        module,
        target,
        fn_signatures,
        variant_tags,
        &HashSet::new(),
        diagnostics,
        HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
        &HashSet::new(),
        &HashMap::new(),
        &std::rc::Rc::default(),
        &[],
    );
}

pub fn lower_hir_function_with_all(
    hir_func: &HirFunction,
    module: &mut NativeModule,
    target: &TargetDescriptor,
    fn_signatures: &HashMap<String, (Vec<HirType>, Option<HirType>)>,
    variant_tags: &HashMap<String, (i64, bool)>,
    module_aliases: &HashSet<String>,
    diagnostics: &Diagnostics,
    rest_functions: &HashMap<String, usize>,
    foreign_param_types: &HashMap<String, Vec<HirType>>,
    foreign_variadic: &HashSet<String>,
    pod_layouts: &HashMap<String, PodLayout>,
    scope: &std::rc::Rc<ModuleScope>,
) {
    lower_hir_function_inner(
        hir_func,
        module,
        target,
        fn_signatures,
        variant_tags,
        module_aliases,
        diagnostics,
        HashSet::new(),
        rest_functions,
        foreign_param_types,
        foreign_variadic,
        pod_layouts,
        scope,
        &[],
    );
}

/// Phase 20.3: Lower an `async fn` into:
/// 1. `__coro_drop_<name>(frame_ptr)` — drops any suspended child future & marks cancelled.
/// 2. `__coro_poll_<name>(frame_ptr, waker_handle) -> poll_status` — state-machine poll function.
/// 3. `<ctor_name>(params...) -> future_handle` — allocates frame, stores params, returns lazy Future.
/// 4. If `name == "main"`, emits exported `main()` calling `adesh_async_block_on(__adesh_async_main_ctor())`.
#[allow(clippy::too_many_arguments)]
fn lower_async_hir_function(
    hir_func: &HirFunction,
    module: &mut NativeModule,
    target: &TargetDescriptor,
    fn_signatures: &HashMap<String, (Vec<HirType>, Option<HirType>)>,
    variant_tags: &HashMap<String, (i64, bool)>,
    module_aliases: &HashSet<String>,
    diagnostics: &Diagnostics,
    enclosing_locals: HashSet<String>,
    rest_functions: &HashMap<String, usize>,
    foreign_param_types: &HashMap<String, Vec<HirType>>,
    foreign_variadic: &HashSet<String>,
    pod_layouts: &HashMap<String, PodLayout>,
    scope: &std::rc::Rc<ModuleScope>,
    top_level_init_stmts: &[HirStmt],
) {
    use crate::backends::native::coroutine::{
        CORO_OFF_CHILD_FUTURE, CORO_OFF_RESULT, CORO_OFF_STATE, CORO_POLL_CANCELLED,
        CORO_POLL_PANICKED, CORO_POLL_READY, CORO_STATE_CANCELLED, CORO_STATE_COMPLETED,
        CORO_STATE_INIT, CORO_STATE_PANICKED, plan_coroutine,
    };

    if !target.arch_descriptor().runtime_capabilities.allocation
        || matches!(
            target.architecture,
            Architecture::X86
                | Architecture::I8086
                | Architecture::Embedded(_)
                | Architecture::Dsp56000
        )
    {
        diagnostics.borrow_mut().push(format!(
            "`async fn {}` requires a 64-bit hosted target with native async runtime support (unsupported on `{}`)",
            hir_func.name,
            target.triple_string()
        ));
        return;
    }

    let is_async_main = hir_func.name == "main";
    let ctor_name = if is_async_main {
        "__adesh_async_main_ctor".to_string()
    } else {
        hir_func.name.clone()
    };
    if module.functions.iter().any(|f| f.name == ctor_name) {
        return;
    }

    let plan = plan_coroutine(hir_func);
    let poll_name = format!("__coro_poll_{}", hir_func.name);
    let drop_name = format!("__coro_drop_{}", hir_func.name);

    // -----------------------------------------------------------------------
    // 1. Emit `__coro_drop_<name>(frame_ptr)`
    // -----------------------------------------------------------------------
    {
        let mut drop_func = MachineFunction::new(&drop_name);
        drop_func.is_exported = false;
        {
            let mut ctx = FunctionLoweringContext::with_signatures(
                &mut drop_func,
                module,
                target,
                Some(HirType::Int),
                fn_signatures.clone(),
                variant_tags.clone(),
            );
            ctx.diagnostics = diagnostics.clone();
            ctx.scope = scope.clone();

            let arg_locs = ctx
                .call_conv
                .classify_incoming_abi_args(&[AbiType::Pointer]);
            let frame_slot = {
                let s = ctx.alloc_stack_slot(8);
                -(s + 8)
            };
            if let Some(ArgumentLocation::Register(p_reg)) = arg_locs.first() {
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(frame_slot),
                    src: MachineOperand::Register(MachineRegister::Physical(*p_reg)),
                });
            }

            let done_lbl = "coro_drop_done".to_string();
            let fptr = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fptr)),
                src: MachineOperand::StackSlot(frame_slot),
            });
            let child = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Load {
                dst: MachineOperand::Register(MachineRegister::Virtual(child)),
                src: MachineOperand::Memory {
                    base: MachineRegister::Virtual(fptr),
                    offset: CORO_OFF_CHILD_FUTURE,
                    index: None,
                },
                size: 8,
            });
            ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(child)),
                rhs: MachineOperand::Immediate(0),
            });
            ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: done_lbl.clone(),
            });
            ctx.emit_call_with_args("adesh_async_future_drop", &[child]);
            let fptr2 = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fptr2)),
                src: MachineOperand::StackSlot(frame_slot),
            });
            let zero_v = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(zero_v)),
                src: MachineOperand::Immediate(0),
            });
            ctx.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Virtual(fptr2),
                    offset: CORO_OFF_CHILD_FUTURE,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(zero_v)),
                size: 8,
            });
            ctx.emit(MachineInstruction::Branch {
                target: done_lbl.clone(),
            });

            let done_id = ctx.func.create_block(&done_lbl);
            ctx.current_block_id = done_id;
            let fptr3 = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fptr3)),
                src: MachineOperand::StackSlot(frame_slot),
            });
            let cancel_v = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(cancel_v)),
                src: MachineOperand::Immediate(CORO_STATE_CANCELLED),
            });
            ctx.emit(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Virtual(fptr3),
                    offset: CORO_OFF_STATE,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(cancel_v)),
                size: 8,
            });
            // Release owned handles stored in coroutine frame slots exactly once.
            for (_, frame_off) in plan.frame_slots.iter().rev() {
                let slot_ptr = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(slot_ptr)),
                    src: MachineOperand::StackSlot(frame_slot),
                });
                let slot_val = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Load {
                    dst: MachineOperand::Register(MachineRegister::Virtual(slot_val)),
                    src: MachineOperand::Memory {
                        base: MachineRegister::Virtual(slot_ptr),
                        offset: *frame_off,
                        index: None,
                    },
                    size: 8,
                });
                ctx.emit_call_with_args("aot_release_handle", &[slot_val]);
                let zero_slot = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(zero_slot)),
                    src: MachineOperand::Immediate(0),
                });
                let slot_ptr2 = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(slot_ptr2)),
                    src: MachineOperand::StackSlot(frame_slot),
                });
                ctx.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Virtual(slot_ptr2),
                        offset: *frame_off,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(zero_slot)),
                    size: 8,
                });
            }
            let ret_reg = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
                src: MachineOperand::Immediate(0),
            });
            ctx.emit(MachineInstruction::Return);
        }
        module.add_function(drop_func);
    }

    // -----------------------------------------------------------------------
    // 2. Emit `__coro_poll_<name>(frame_ptr, waker_handle) -> poll_status`
    // -----------------------------------------------------------------------
    {
        let mut poll_func = MachineFunction::new(&poll_name);
        poll_func.is_exported = false;
        {
            let mut ctx = FunctionLoweringContext::with_signatures(
                &mut poll_func,
                module,
                target,
                Some(HirType::Int),
                fn_signatures.clone(),
                variant_tags.clone(),
            );
            ctx.module_aliases = module_aliases.clone();
            ctx.diagnostics = diagnostics.clone();
            ctx.enclosing_locals = enclosing_locals;
            ctx.rest_functions = rest_functions.clone();
            ctx.foreign_param_types = foreign_param_types.clone();
            ctx.foreign_variadic = foreign_variadic.clone();
            ctx.pod_layouts = pod_layouts.clone();
            ctx.scope = scope.clone();

            // Receive incoming C-ABI args: (frame_ptr, waker_handle).
            let arg_locs = ctx
                .call_conv
                .classify_incoming_abi_args(&[AbiType::Pointer, AbiType::i64()]);
            let frame_slot = {
                let s = ctx.alloc_stack_slot(8);
                -(s + 8)
            };
            let waker_slot = {
                let s = ctx.alloc_stack_slot(8);
                -(s + 8)
            };
            if let Some(ArgumentLocation::Register(r0)) = arg_locs.first() {
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(frame_slot),
                    src: MachineOperand::Register(MachineRegister::Physical(*r0)),
                });
            }
            if let Some(ArgumentLocation::Register(r1)) = arg_locs.get(1) {
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(waker_slot),
                    src: MachineOperand::Register(MachineRegister::Physical(*r1)),
                });
            }

            ctx.coro_frame_slot = Some(frame_slot);
            ctx.coro_waker_slot = Some(waker_slot);
            ctx.coro_next_state = 1;

            // Pre-allocate deterministic stack slots for all parameters and live locals.
            let mut param_types: HashMap<String, Option<HirType>> = HashMap::new();
            for (p_name, p_ty, _) in &hir_func.params {
                let bind = p_name.trim_start_matches("...").to_string();
                param_types.insert(bind, p_ty.clone());
            }

            for (var_name, frame_off) in &plan.frame_slots {
                let s = ctx.alloc_stack_slot(8);
                let stack_off = -(s + 8);
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(stack_off),
                    src: MachineOperand::Immediate(0),
                });
                ctx.coro_live_slots
                    .insert(var_name.clone(), (stack_off, *frame_off));
                ctx.coro_live_ordered
                    .push((var_name.clone(), stack_off, *frame_off));
                let ty = param_types.get(var_name).cloned().flatten();
                ctx.declare_local(var_name, stack_off, ty);
                if param_types.contains_key(var_name) {
                    ctx.param_names.insert(var_name.clone());
                }
            }

            // All frame-persisted locals escape the poll invocation so tracked scopes
            // never prematurely free heap values held across a suspension point.
            ctx.escaping_vars = compute_escaping_vars(&plan.prepared_body);
            ctx.boxed_vars = compute_boxed_vars(&plan.prepared_body);
            for (var_name, _) in &plan.frame_slots {
                ctx.escaping_vars.insert(var_name.clone());
            }

            let dispatch_lbl = "coro_dispatch".to_string();
            let entry0_lbl = "coro_entry_0".to_string();
            ctx.emit(MachineInstruction::Branch {
                target: dispatch_lbl.clone(),
            });

            // Block `coro_entry_0`: initial poll (state == 0). Load parameters from frame.
            let entry0_id = ctx.func.create_block(&entry0_lbl);
            ctx.current_block_id = entry0_id;
            let init_fptr = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(init_fptr)),
                src: MachineOperand::StackSlot(frame_slot),
            });
            for (p_name, _, _) in &hir_func.params {
                let bind = p_name.trim_start_matches("...");
                if let Some(&(stack_off, frame_off)) = ctx.coro_live_slots.get(bind) {
                    let tmp = ctx.func.alloc_vreg();
                    ctx.emit(MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(tmp)),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Virtual(init_fptr),
                            offset: frame_off,
                            index: None,
                        },
                        size: 8,
                    });
                    ctx.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(stack_off),
                        src: MachineOperand::Register(MachineRegister::Virtual(tmp)),
                    });
                }
            }

            // Lower normalized body statements.
            for stmt in &plan.prepared_body {
                ctx.lower_statement(stmt);
            }

            // Implicit fallthrough completion (if body did not end in Return/Branch).
            let last_terminated = ctx
                .func
                .blocks
                .iter()
                .find(|b| b.id == ctx.current_block_id)
                .and_then(|b| b.instructions.last())
                .is_some_and(|i| {
                    matches!(
                        i,
                        MachineInstruction::Return | MachineInstruction::Branch { .. }
                    )
                });
            if !last_terminated {
                ctx.run_defers();
                // Fallthrough must release owned locals. Frame drop only sees
                // slots that were live across an await, and a completed poll
                // otherwise leaves stack-only instances undestroyed.
                ctx.emit_coro_complete_cleanup(None);
                let end_fptr = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(end_fptr)),
                    src: MachineOperand::StackSlot(frame_slot),
                });
                let zero_r = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(zero_r)),
                    src: MachineOperand::Immediate(0),
                });
                ctx.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Virtual(end_fptr),
                        offset: CORO_OFF_RESULT,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(zero_r)),
                    size: 8,
                });
                let done_st = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(done_st)),
                    src: MachineOperand::Immediate(CORO_STATE_COMPLETED),
                });
                ctx.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Virtual(end_fptr),
                        offset: CORO_OFF_STATE,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(done_st)),
                    size: 8,
                });
                let ret_reg = ctx.return_reg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
                    src: MachineOperand::Immediate(CORO_POLL_READY),
                });
                ctx.emit(MachineInstruction::Return);
            }

            // State-machine dispatch table block.
            let dispatch_id = ctx.func.create_block(&dispatch_lbl);
            ctx.current_block_id = dispatch_id;
            let d_fptr = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(d_fptr)),
                src: MachineOperand::StackSlot(frame_slot),
            });
            let d_state = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Load {
                dst: MachineOperand::Register(MachineRegister::Virtual(d_state)),
                src: MachineOperand::Memory {
                    base: MachineRegister::Virtual(d_fptr),
                    offset: CORO_OFF_STATE,
                    index: None,
                },
                size: 8,
            });
            ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(d_state)),
                rhs: MachineOperand::Immediate(CORO_STATE_INIT),
            });
            ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: entry0_lbl,
            });
            let resume_targets = ctx.coro_resume_targets.clone();
            for (sid, rlabel) in resume_targets {
                ctx.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(d_state)),
                    rhs: MachineOperand::Immediate(sid),
                });
                ctx.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::Equal,
                    target: rlabel,
                });
            }

            // Terminal states (poll after completion / cancel / panic).
            let cancel_ret_lbl = "coro_term_cancelled".to_string();
            let panic_ret_lbl = "coro_term_panicked".to_string();
            ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(d_state)),
                rhs: MachineOperand::Immediate(CORO_STATE_CANCELLED),
            });
            ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: cancel_ret_lbl.clone(),
            });
            ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(d_state)),
                rhs: MachineOperand::Immediate(CORO_STATE_PANICKED),
            });
            ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: panic_ret_lbl.clone(),
            });
            let ret_ready = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(ret_ready)),
                src: MachineOperand::Immediate(CORO_POLL_READY),
            });
            ctx.emit(MachineInstruction::Return);

            let cancel_id = ctx.func.create_block(&cancel_ret_lbl);
            ctx.current_block_id = cancel_id;
            let ret_c = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(ret_c)),
                src: MachineOperand::Immediate(CORO_POLL_CANCELLED),
            });
            ctx.emit(MachineInstruction::Return);

            let panic_id = ctx.func.create_block(&panic_ret_lbl);
            ctx.current_block_id = panic_id;
            let ret_p = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(ret_p)),
                src: MachineOperand::Immediate(CORO_POLL_PANICKED),
            });
            ctx.emit(MachineInstruction::Return);

            ctx.strip_unneeded_tracked_scopes();
            ctx.finalize_eh_landing_pads();
        }
        module.add_function(poll_func);
    }

    // -----------------------------------------------------------------------
    // 3. Emit constructor `<ctor_name>(params...) -> future_handle`
    // -----------------------------------------------------------------------
    {
        let mut ctor_func = MachineFunction::new(&ctor_name);
        ctor_func.is_exported = !is_async_main;
        {
            let mut ctx = FunctionLoweringContext::with_signatures(
                &mut ctor_func,
                module,
                target,
                Some(HirType::Int),
                fn_signatures.clone(),
                variant_tags.clone(),
            );
            ctx.diagnostics = diagnostics.clone();
            ctx.scope = scope.clone();

            let param_abi_types: Vec<AbiType> = hir_func
                .params
                .iter()
                .map(|(_, ty, _)| ctx.abi_type(ty.as_ref()))
                .collect();
            let arg_locs = ctx.call_conv.classify_incoming_abi_args(&param_abi_types);

            // Spill incoming parameters into stack slots before calling `adesh_async_frame_alloc`.
            let mut saved_params: Vec<(i32 /* stack_off */, i32 /* frame_off */)> = Vec::new();
            for (idx, (p_name, _, _)) in hir_func.params.iter().enumerate() {
                let bind = p_name.trim_start_matches("...");
                let s = ctx.alloc_stack_slot(8);
                let stack_off = -(s + 8);
                if let Some(loc) = arg_locs.get(idx) {
                    match loc {
                        ArgumentLocation::Register(p_reg)
                        | ArgumentLocation::FloatRegister(p_reg)
                        | ArgumentLocation::VectorRegister(p_reg)
                        | ArgumentLocation::IndirectByReference(p_reg) => {
                            ctx.emit(MachineInstruction::Move {
                                dst: MachineOperand::StackSlot(stack_off),
                                src: MachineOperand::Register(MachineRegister::Physical(*p_reg)),
                            });
                        }
                        ArgumentLocation::Stack(stack_arg)
                        | ArgumentLocation::IndirectStack(stack_arg) => {
                            ctx.emit(MachineInstruction::Load {
                                dst: MachineOperand::StackSlot(stack_off),
                                src: MachineOperand::Memory {
                                    base: MachineRegister::Physical(ctx.frame_pointer_reg()),
                                    offset: stack_arg.offset,
                                    index: None,
                                },
                                size: 8,
                            });
                        }
                        _ => {}
                    }
                }
                if let Some(&frame_off) = plan.frame_slot_map.get(bind) {
                    saved_params.push((stack_off, frame_off));
                }
            }

            // Allocate coroutine frame on heap.
            let size_v = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(size_v)),
                src: MachineOperand::Immediate(plan.frame_size_bytes as i64),
            });
            let poll_sym_v = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(poll_sym_v)),
                src: MachineOperand::Symbol(poll_name),
            });
            let drop_sym_v = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(drop_sym_v)),
                src: MachineOperand::Symbol(drop_name),
            });
            ctx.emit_call_with_args("adesh_async_frame_alloc", &[size_v, poll_sym_v, drop_sym_v]);
            let frame_ptr = ctx.func.alloc_vreg();
            let ret_phys = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(frame_ptr)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            });

            // Copy incoming parameters into heap frame payload.
            for (stack_off, frame_off) in saved_params {
                let pv = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(pv)),
                    src: MachineOperand::StackSlot(stack_off),
                });
                ctx.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Virtual(frame_ptr),
                        offset: frame_off,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(pv)),
                    size: 8,
                });
            }

            // Wrap frame into a future handle and return it.
            ctx.emit_call_with_args("adesh_async_future_from_frame", &[frame_ptr]);
            let fut_handle = ctx.func.alloc_vreg();
            let ret_phys2 = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fut_handle)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys2)),
            });
            let ret_phys3 = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(ret_phys3)),
                src: MachineOperand::Register(MachineRegister::Virtual(fut_handle)),
            });
            ctx.emit(MachineInstruction::Return);
        }
        module.add_function(ctor_func);
    }

    // -----------------------------------------------------------------------
    // 4. If `async fn main()`, emit exported `main()` calling `adesh_async_block_on`
    // -----------------------------------------------------------------------
    if is_async_main {
        let mut main_func = MachineFunction::new("main");
        main_func.is_exported = true;
        {
            let mut ctx = FunctionLoweringContext::with_signatures(
                &mut main_func,
                module,
                target,
                Some(HirType::Int),
                fn_signatures.clone(),
                variant_tags.clone(),
            );
            ctx.module_aliases = module_aliases.clone();
            ctx.diagnostics = diagnostics.clone();
            ctx.rest_functions = rest_functions.clone();
            ctx.foreign_param_types = foreign_param_types.clone();
            ctx.foreign_variadic = foreign_variadic.clone();
            ctx.pod_layouts = pod_layouts.clone();
            ctx.scope = scope.clone();

            for stmt in top_level_init_stmts {
                match stmt {
                    HirStmt::Let { name, ty, init, .. } if ctx.global_for(name).is_some() => {
                        let (sym, _, is_tls) = ctx.global_for(name).expect("checked above");
                        if let Some(expr) = init {
                            let vreg = ctx.lower_expression(expr);
                            let vreg = ctx.coerce_to_declared_float(ty.as_ref(), expr, vreg);
                            let src_ty =
                                ctx.normalize_target_int_type(expr, ctx.infer_expr_type(expr));
                            let vreg =
                                ctx.widen_to_32_if_needed(vreg, src_ty.as_ref(), ty.as_ref());
                            ctx.emit_global_store(&sym, vreg, is_tls);
                        }
                    }
                    _ => ctx.lower_statement(stmt),
                }
            }

            ctx.emit_call_with_args(&ctor_name, &[]);
            let fut = ctx.func.alloc_vreg();
            let ret_phys = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(fut)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys)),
            });
            ctx.emit_call_with_args("adesh_async_block_on", &[fut]);
            let res = ctx.func.alloc_vreg();
            let ret_phys2 = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(res)),
                src: MachineOperand::Register(MachineRegister::Physical(ret_phys2)),
            });
            let ret_phys3 = ctx.return_reg();
            ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(ret_phys3)),
                src: MachineOperand::Register(MachineRegister::Virtual(res)),
            });
            ctx.emit(MachineInstruction::Return);
        }
        module.add_function(main_func);
    }
}

fn lower_hir_function_inner(
    hir_func: &HirFunction,
    module: &mut NativeModule,
    target: &TargetDescriptor,
    fn_signatures: &HashMap<String, (Vec<HirType>, Option<HirType>)>,
    variant_tags: &HashMap<String, (i64, bool)>,
    module_aliases: &HashSet<String>,
    diagnostics: &Diagnostics,
    enclosing_locals: HashSet<String>,
    rest_functions: &HashMap<String, usize>,
    foreign_param_types: &HashMap<String, Vec<HirType>>,
    foreign_variadic: &HashSet<String>,
    pod_layouts: &HashMap<String, PodLayout>,
    scope: &std::rc::Rc<ModuleScope>,
    top_level_init_stmts: &[HirStmt],
) {
    if hir_func.is_async {
        lower_async_hir_function(
            hir_func,
            module,
            target,
            fn_signatures,
            variant_tags,
            module_aliases,
            diagnostics,
            enclosing_locals,
            rest_functions,
            foreign_param_types,
            foreign_variadic,
            pod_layouts,
            scope,
            top_level_init_stmts,
        );
        return;
    }
    if module.functions.iter().any(|f| f.name == hir_func.name) {
        return;
    }
    let mut func = MachineFunction::new(&hir_func.name);
    func.is_exported = hir_func.is_exported || hir_func.name == "main";

    {
        let mut ctx = FunctionLoweringContext::with_signatures(
            &mut func,
            module,
            target,
            hir_func.ret_type.clone(),
            fn_signatures.clone(),
            variant_tags.clone(),
        );
        ctx.module_aliases = module_aliases.clone();
        ctx.diagnostics = diagnostics.clone();
        ctx.enclosing_locals = enclosing_locals;
        ctx.rest_functions = rest_functions.clone();
        ctx.foreign_param_types = foreign_param_types.clone();
        ctx.foreign_variadic = foreign_variadic.clone();
        ctx.pod_layouts = pod_layouts.clone();
        ctx.scope = scope.clone();
        if target.architecture == Architecture::X86
            && (FunctionLoweringContext::is_wide_integer_type(hir_func.ret_type.as_ref())
                || hir_func
                    .params
                    .iter()
                    .any(|(_, ty, _)| FunctionLoweringContext::is_wide_integer_type(ty.as_ref())))
        {
            ctx.unsupported("64-bit integer signatures on i686");
        }
        if target.architecture == Architecture::I8086
            && (FunctionLoweringContext::is_overwide_for_i8086(hir_func.ret_type.as_ref())
                || hir_func
                    .params
                    .iter()
                    .any(|(_, ty, _)| FunctionLoweringContext::is_overwide_for_i8086(ty.as_ref())))
        {
            ctx.unsupported("64-bit integer signatures on 16-bit i8086");
        }
        if target.architecture == Architecture::Embedded(EmbeddedArchitecture::Avr)
            && (FunctionLoweringContext::is_wide_integer_type(hir_func.ret_type.as_ref())
                || hir_func
                    .params
                    .iter()
                    .any(|(_, ty, _)| FunctionLoweringContext::is_wide_integer_type(ty.as_ref())))
        {
            ctx.unsupported("64-bit integer signatures on 8-bit AVR ATmega328P");
        }
        if target.architecture == Architecture::Dsp56000
            && (FunctionLoweringContext::is_wide_integer_type(hir_func.ret_type.as_ref())
                || hir_func
                    .params
                    .iter()
                    .any(|(_, ty, _)| FunctionLoweringContext::is_wide_integer_type(ty.as_ref())))
        {
            ctx.unsupported("64-bit integer signatures on 24-bit DSP56000");
        }
        if !target.arch_descriptor().hardware_float
            && (is_float_type(hir_func.ret_type.as_ref())
                || hir_func
                    .params
                    .iter()
                    .any(|(_, ty, _)| is_float_type(ty.as_ref())))
        {
            ctx.unsupported("floating-point signatures on target without hardware FPU");
        }
        if target.architecture == Architecture::X86
            && (is_f32_type(hir_func.ret_type.as_ref())
                || hir_func
                    .params
                    .iter()
                    .any(|(_, ty, _)| is_f32_type(ty.as_ref())))
        {
            ctx.unsupported("32-bit float (`f32`) signatures on i686 (only `f64` is supported)");
        }

        let ret_abi = ctx.abi_type(hir_func.ret_type.as_ref());
        let ret_loc = ctx.call_conv.classify_return_location(&ret_abi);
        let is_sret = matches!(ret_loc, ReturnLocation::HiddenSret(_));
        if is_sret {
            match target.architecture {
                Architecture::X86 => ctx.func.callee_pops_ret_bytes = 4,
                Architecture::I8086 | Architecture::Embedded(EmbeddedArchitecture::Avr) => {
                    ctx.func.callee_pops_ret_bytes = 2
                }
                Architecture::Dsp56000 => ctx.func.callee_pops_ret_bytes = 1,
                _ => {}
            }
        }

        let mut param_abi_types: Vec<AbiType> = Vec::new();
        if is_sret {
            param_abi_types.push(AbiType::Pointer);
        }
        param_abi_types.extend(
            hir_func
                .params
                .iter()
                .map(|(_, ty, _)| ctx.abi_type(ty.as_ref())),
        );

        let arg_locations = ctx.call_conv.classify_incoming_abi_args(&param_abi_types);

        let mut loc_idx = 0;
        if is_sret {
            let ptr_sz = ctx.scalar_slot_size();
            let slot = ctx.alloc_stack_slot(ptr_sz);
            let off = -(slot + ptr_sz);
            ctx.sret_slot = Some(off);
            match &arg_locations[loc_idx] {
                ArgumentLocation::Register(p_reg)
                | ArgumentLocation::IndirectByReference(p_reg) => {
                    ctx.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Register(MachineRegister::Physical(*p_reg)),
                    });
                }
                ArgumentLocation::Stack(stack_arg) | ArgumentLocation::IndirectStack(stack_arg) => {
                    ctx.emit(MachineInstruction::Load {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Physical(ctx.frame_pointer_reg()),
                            offset: stack_arg.offset,
                            index: None,
                        },
                        size: ptr_sz as u8,
                    });
                }
                _ => {}
            }
            loc_idx += 1;
        }

        for (p_name, p_ty, _) in &hir_func.params {
            // Rest parameters are named "...name" in HIR; the incoming last
            // argument is the packed rest array (built by the caller), and the
            // body references the stripped name.
            let bind_name = p_name.trim_start_matches("...");
            let slot_size = ctx.local_slot_size(p_ty.as_ref());
            let slot = ctx.alloc_stack_slot(slot_size);
            let off = -(slot + slot_size);
            match &arg_locations[loc_idx] {
                ArgumentLocation::Register(p_reg)
                | ArgumentLocation::FloatRegister(p_reg)
                | ArgumentLocation::VectorRegister(p_reg)
                | ArgumentLocation::IndirectByReference(p_reg) => {
                    ctx.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Register(MachineRegister::Physical(*p_reg)),
                    });
                }
                ArgumentLocation::Stack(stack_arg) | ArgumentLocation::IndirectStack(stack_arg) => {
                    ctx.emit(MachineInstruction::Load {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Memory {
                            base: MachineRegister::Physical(ctx.frame_pointer_reg()),
                            offset: stack_arg.offset,
                            index: None,
                        },
                        size: slot_size as u8,
                    });
                }
                ArgumentLocation::Pair(r1, r2) => {
                    let pair_step = if target.architecture == Architecture::Dsp56000 {
                        1
                    } else {
                        2
                    };
                    ctx.emit(MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(off),
                        src: MachineOperand::Register(MachineRegister::Physical(*r1)),
                    });
                    if slot_size >= pair_step * 2 {
                        ctx.emit(MachineInstruction::Move {
                            dst: MachineOperand::StackSlot(off + pair_step),
                            src: MachineOperand::Register(MachineRegister::Physical(*r2)),
                        });
                    }
                }
            }
            ctx.declare_local(bind_name, off, p_ty.clone());
            ctx.param_names.insert(bind_name.to_string());
            // Adesh constructors/methods accept both `this` and `self` in
            // source; HIR keeps whichever the author wrote, while class
            // lowering always names the receiver parameter `this`.
            if bind_name == "this" && !ctx.local_vars.contains_key("self") {
                ctx.declare_local("self", off, p_ty.clone());
                ctx.param_names.insert("self".to_string());
            }
            loc_idx += 1;
        }

        // Root tracked scope for the function body: every `alloc` inside
        // associates with this frame (or a nested block scope) and is freed
        // on return / fallthrough even if RAII free insertion missed a path.
        ctx.escaping_vars = compute_escaping_vars(&hir_func.body);
        ctx.boxed_vars = compute_boxed_vars(&hir_func.body);
        ctx.enter_tracked_scope();

        for stmt in top_level_init_stmts {
            match stmt {
                HirStmt::Let { name, ty, init, .. } if ctx.global_for(name).is_some() => {
                    let (sym, _, is_tls) = ctx.global_for(name).expect("checked above");
                    if let Some(expr) = init {
                        let vreg = ctx.lower_expression(expr);
                        let vreg = ctx.coerce_to_declared_float(ty.as_ref(), expr, vreg);
                        let src_ty = ctx.normalize_target_int_type(expr, ctx.infer_expr_type(expr));
                        let vreg = ctx.widen_to_32_if_needed(vreg, src_ty.as_ref(), ty.as_ref());
                        ctx.emit_global_store(&sym, vreg, is_tls);
                    }
                }
                _ => ctx.lower_statement(stmt),
            }
        }

        for stmt in hir_func.body.iter() {
            ctx.lower_statement(stmt);
        }

        // Ensure last instruction is return
        let last_is_ret = ctx
            .func
            .blocks
            .last()
            .and_then(|b| b.instructions.last())
            .map_or(false, |i| matches!(i, MachineInstruction::Return));
        if !last_is_ret {
            // Falling off the end still runs pending defers.
            ctx.run_defers();
            ctx.cleanup_all_local_handles(None);
            ctx.exit_all_tracked_scopes();
            if ctx.func.name == "main" {
                ctx.emit_uncaught_exception_exit();
            }
            if let Some(sret_off) = ctx.sret_slot {
                let sret_ptr = ctx.func.alloc_vreg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(sret_ptr)),
                    src: MachineOperand::StackSlot(sret_off),
                });
                let ret_reg = ctx.return_reg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
                    src: MachineOperand::Register(MachineRegister::Virtual(sret_ptr)),
                });
            } else if ctx.func.name != "main"
                && ctx.func_ret_type.is_none()
                && ctx.target.arch_descriptor().runtime_capabilities.allocation
            {
                ctx.emit_call_with_args("aot_make_null", &[]);
            } else {
                let ret_reg = ctx.return_reg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
                    src: MachineOperand::Immediate(0),
                });
            }
            ctx.emit(MachineInstruction::Return);
        }
        ctx.strip_unneeded_tracked_scopes();
        ctx.finalize_eh_landing_pads();
    }

    module.add_function(func);
}

/// Collect signatures of functions declared as *statements* (fn statements,
/// extends, inline classes) into the module-wide signature map.
/// Return type recorded in call-site signatures. An untyped function whose
/// every `return` yields the same integer-register type (int, bool, string)
/// gets that type so results are boxed correctly (a bare `0` is otherwise
/// indistinguishable from null). Floats are excluded: they change the
/// return register, which the callee picks from its declared type alone.
fn sig_ret_type(declared: &Option<HirType>, body: &[HirStmt]) -> Option<HirType> {
    if declared.is_some() {
        return declared.clone();
    }
    fn infer_return(expr: &HirExpr, locals: &HashMap<String, HirType>) -> Option<HirType> {
        if let HirExpr::LoadVar(name) = expr {
            return locals
                .get(name)
                .cloned()
                .or_else(|| infer_hir_expr_type(expr));
        }
        if let HirExpr::BinaryOp(lhs, op, rhs) = expr
            && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div)
            && infer_return(lhs, locals).is_none() != infer_return(rhs, locals).is_none()
        {
            // `x * 2` is a float if the untyped `x` is one.
            return None;
        }
        infer_hir_expr_type(expr)
    }
    fn walk(
        stmts: &[HirStmt],
        locals: &mut HashMap<String, HirType>,
        out: &mut Vec<Option<HirType>>,
    ) {
        for s in stmts {
            match s {
                HirStmt::Let { name, ty, init, .. } => {
                    let inferred = ty
                        .clone()
                        .or_else(|| init.as_ref().and_then(|expr| infer_return(expr, locals)));
                    if let Some(inferred) = inferred {
                        locals.insert(name.clone(), inferred);
                    }
                }
                HirStmt::Return(Some(e)) => out.push(infer_return(e, locals)),
                HirStmt::Return(None) => out.push(None),
                HirStmt::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    walk(std::slice::from_ref(then_branch), locals, out);
                    if let Some(b) = else_branch {
                        walk(std::slice::from_ref(b), locals, out);
                    }
                }
                HirStmt::While { body, .. } | HirStmt::ForIn { body, .. } => {
                    walk(std::slice::from_ref(body), locals, out)
                }
                HirStmt::Block(b) => walk(b, locals, out),
                HirStmt::TryCatch {
                    try_block,
                    catch_block,
                    ..
                } => {
                    walk(std::slice::from_ref(try_block), locals, out);
                    walk(std::slice::from_ref(catch_block), locals, out);
                }
                HirStmt::Unsafe(b) | HirStmt::Defer(b) => {
                    walk(std::slice::from_ref(b), locals, out)
                }
                _ => {}
            }
        }
    }
    let mut rets = Vec::new();
    let mut locals = HashMap::new();
    walk(body, &mut locals, &mut rets);
    let first = rets.first()?.clone()?;
    if !matches!(
        first,
        HirType::Int | HirType::Bool | HirType::String | HirType::Instance(_) | HirType::Class(_)
    ) {
        return None;
    }
    rets.iter()
        .all(|t| t.as_ref() == Some(&first))
        .then_some(first)
}

/// An `extend on Target` method lowers like a class method: `Target_name`
/// with an explicit leading `this`.
fn extend_method_function(target: &str, m: &HirFunction) -> HirFunction {
    // Use the clean struct name (stripping __module_{id}_ prefix added by
    // link_ast for imported modules) so method names match the __struct tag.
    let clean_target = clean_type_name(target);
    let mut func = m.clone();
    func.name = format!("{}_{}", clean_target, m.name);
    if func.params.first().is_none_or(|(n, _, _)| n != "this") {
        func.params.insert(
            0,
            (
                "this".to_string(),
                Some(HirType::Instance(target.to_string())),
                None,
            ),
        );
    }
    func.is_exported = true;
    func
}

fn collect_class_info(
    stmts: &[HirStmt],
    parents: &mut HashMap<String, String>,
    owners: &mut HashMap<String, Vec<String>>,
    fields: &mut HashMap<String, Vec<(String, Option<HirExpr>)>>,
) {
    for s in stmts {
        match s {
            HirStmt::ClassDef(cls) => {
                if let Some(parent) = &cls.extends {
                    parents.insert(cls.name.clone(), parent.clone());
                }
                fields.insert(cls.name.clone(), cls.fields.clone());
                for m in &cls.methods {
                    owners
                        .entry(m.name.clone())
                        .or_default()
                        .push(cls.name.clone());
                }
            }
            HirStmt::Extend {
                target, methods, ..
            } => {
                // Use clean struct name for owner tracking to match method
                // mangling.
                let clean_target = clean_type_name(target);
                for m in methods {
                    owners
                        .entry(m.name.clone())
                        .or_default()
                        .push(clean_target.to_string());
                }
            }
            HirStmt::Block(inner) => collect_class_info(inner, parents, owners, fields),
            _ => {}
        }
    }
}

fn collect_stmt_signatures(
    stmts: &[HirStmt],
    sigs: &mut HashMap<String, (Vec<HirType>, Option<HirType>)>,
    struct_fields: &HashMap<String, HashMap<String, HirType>>,
) {
    for s in stmts {
        match s {
            HirStmt::FunctionDef {
                name,
                params,
                body,
                ret_type,
                ..
            } => {
                let param_tys: Vec<HirType> = params
                    .iter()
                    .map(|(_, ty, _)| ty.clone().unwrap_or(HirType::Int))
                    .collect();
                sigs.insert(name.clone(), (param_tys, sig_ret_type(ret_type, body)));
            }
            HirStmt::Extend {
                target, methods, ..
            } => {
                for m in methods {
                    let method = extend_method_function(target, m);
                    let param_tys: Vec<HirType> = method
                        .params
                        .iter()
                        .map(|(_, ty, _)| ty.clone().unwrap_or(HirType::Int))
                        .collect();
                    let ret = sig_ret_type(&m.ret_type, &m.body).or_else(|| {
                        let clean = clean_type_name(target);
                        let fields = struct_fields.get(clean)?;
                        m.body.iter().find_map(|st| match st {
                            HirStmt::Return(Some(HirExpr::MemberAccess(recv, f)))
                                if matches!(&**recv, HirExpr::This)
                                    || matches!(&**recv, HirExpr::LoadVar(n) if n == "this") =>
                            {
                                fields.get(f).filter(|t| !is_float_type(Some(t))).cloned()
                            }
                            _ => None,
                        })
                    });
                    sigs.insert(method.name, (param_tys, ret));
                }
            }
            HirStmt::ClassDef(cls) => {
                for m in cls.methods.iter().chain(cls.static_methods.iter()) {
                    let param_tys: Vec<HirType> = m
                        .params
                        .iter()
                        .map(|(_, ty)| ty.clone().unwrap_or(HirType::Int))
                        .collect();
                    sigs.insert(
                        format!("{}_{}", cls.name, m.name),
                        (param_tys, sig_ret_type(&m.ret_type, &m.body)),
                    );
                }
            }
            HirStmt::Block(inner) => collect_stmt_signatures(inner, sigs, struct_fields),
            _ => {}
        }
    }
}

/// Bake a scalar TLS initializer into 8 little-endian bytes.
/// Non-literal / missing inits get a zero image; runtime stores can overwrite.
fn tls_init_bytes(init: Option<&HirExpr>) -> Vec<u8> {
    match init {
        Some(HirExpr::Literal(HirLiteral::Int(n))) => (*n as i64).to_le_bytes().to_vec(),
        Some(HirExpr::UnaryOp(UnaryOp::Neg, inner)) => match inner.as_ref() {
            HirExpr::Literal(HirLiteral::Int(n)) => n.wrapping_neg().to_le_bytes().to_vec(),
            HirExpr::Literal(HirLiteral::Float(f) | HirLiteral::F64(f)) => {
                (-*f).to_bits().to_le_bytes().to_vec()
            }
            _ => vec![0u8; 8],
        },
        Some(HirExpr::Literal(HirLiteral::Float(f) | HirLiteral::F64(f))) => {
            f.to_bits().to_le_bytes().to_vec()
        }
        Some(HirExpr::Literal(HirLiteral::Bool(b))) => {
            (if *b { 1i64 } else { 0i64 }).to_le_bytes().to_vec()
        }
        _ => vec![0u8; 8],
    }
}

/// Collect variable names read or written inside function bodies (top-level
/// functions, nested `fn`s, class/extend methods, lambdas). With
/// `in_fn == false` only the nested function bodies of `stmts` count.
fn collect_fn_var_refs_stmts(stmts: &[HirStmt], in_fn: bool, out: &mut HashSet<String>) {
    for s in stmts {
        collect_fn_var_refs_stmt(s, in_fn, out);
    }
}

fn collect_fn_var_refs_stmt(stmt: &HirStmt, in_fn: bool, out: &mut HashSet<String>) {
    let e = |x: &HirExpr, out: &mut HashSet<String>| collect_fn_var_refs_expr(x, in_fn, out);
    match stmt {
        HirStmt::Let { init, .. } | HirStmt::LetTuple { init, .. } => {
            if let Some(i) = init {
                e(i, out);
            }
        }
        HirStmt::Assign { target, value, .. } => {
            e(target, out);
            e(value, out);
        }
        HirStmt::Expr(x) | HirStmt::Throw(x) | HirStmt::Jump(x) => e(x, out),
        HirStmt::Return(x) => {
            if let Some(x) = x {
                e(x, out);
            }
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            e(cond, out);
            collect_fn_var_refs_stmt(then_branch, in_fn, out);
            if let Some(b) = else_branch {
                collect_fn_var_refs_stmt(b, in_fn, out);
            }
        }
        HirStmt::While { cond, body } => {
            e(cond, out);
            collect_fn_var_refs_stmt(body, in_fn, out);
        }
        HirStmt::ForIn { iter, body, .. } => {
            e(iter, out);
            collect_fn_var_refs_stmt(body, in_fn, out);
        }
        HirStmt::Block(b) => collect_fn_var_refs_stmts(b, in_fn, out),
        HirStmt::FunctionDef { params, body, .. } => {
            for (_, _, d) in params {
                if let Some(d) = d {
                    collect_fn_var_refs_expr(d, true, out);
                }
            }
            collect_fn_var_refs_stmts(body, true, out);
        }
        HirStmt::ClassDef(cls) => {
            for m in cls.methods.iter().chain(cls.static_methods.iter()) {
                collect_fn_var_refs_stmts(&m.body, true, out);
            }
        }
        HirStmt::Extend { methods, .. } => {
            for m in methods {
                collect_fn_var_refs_stmts(&m.body, true, out);
            }
        }
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_fn_var_refs_stmt(try_block, in_fn, out);
            collect_fn_var_refs_stmt(catch_block, in_fn, out);
        }
        HirStmt::Region { body, .. } | HirStmt::Defer(body) | HirStmt::Unsafe(body) => {
            collect_fn_var_refs_stmt(body, in_fn, out)
        }
        HirStmt::Break
        | HirStmt::Continue
        | HirStmt::Import { .. }
        | HirStmt::ImportDefault { .. }
        | HirStmt::ImportNames { .. } => {}
    }
}

/// Locals that must be heap-cell boxed: captured by a nested lambda/IIFE and
/// mutated either in the enclosing function or inside that lambda.
fn compute_boxed_vars(body: &[HirStmt]) -> HashSet<String> {
    let assigned = collect_assigned_names(body);
    let mut lambdas: Vec<(Vec<(String, Option<HirType>)>, std::sync::Arc<Vec<HirStmt>>)> =
        Vec::new();
    for stmt in body {
        collect_lambdas_for_boxing(stmt, &mut lambdas);
    }
    let mut boxed = HashSet::new();
    for (params, lambda_body) in lambdas {
        let free = free_vars_for_boxing(&params, lambda_body.as_slice());
        let mutated_in_lambda = collect_assigned_names(lambda_body.as_slice());
        for v in free {
            if mutated_in_lambda.contains(&v) || assigned.contains(&v) {
                boxed.insert(v);
            }
        }
    }
    boxed
}

fn collect_assigned_names(body: &[HirStmt]) -> HashSet<String> {
    let mut assigned = HashSet::new();
    for stmt in body {
        collect_assigned_names_stmt(stmt, &mut assigned);
    }
    assigned
}

fn collect_assigned_names_stmt(stmt: &HirStmt, assigned: &mut HashSet<String>) {
    match stmt {
        HirStmt::Assign { target, value, .. } => {
            if let HirExpr::LoadVar(name) = target {
                assigned.insert(name.clone());
            }
            collect_assigned_names_expr(value, assigned);
            collect_assigned_names_expr(target, assigned);
        }
        HirStmt::Let { init: Some(e), .. } | HirStmt::LetTuple { init: Some(e), .. } => {
            collect_assigned_names_expr(e, assigned);
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_assigned_names_expr(cond, assigned);
            collect_assigned_names_stmt(then_branch, assigned);
            if let Some(e) = else_branch {
                collect_assigned_names_stmt(e, assigned);
            }
        }
        HirStmt::While { cond, body, .. } => {
            collect_assigned_names_expr(cond, assigned);
            collect_assigned_names_stmt(body, assigned);
        }
        HirStmt::ForIn { iter, body, .. } => {
            collect_assigned_names_expr(iter, assigned);
            collect_assigned_names_stmt(body, assigned);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_assigned_names_stmt(s, assigned);
            }
        }
        HirStmt::Unsafe(inner) | HirStmt::Defer(inner) | HirStmt::Region { body: inner, .. } => {
            collect_assigned_names_stmt(inner, assigned);
        }
        HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Throw(e) | HirStmt::Jump(e) => {
            collect_assigned_names_expr(e, assigned);
        }
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_assigned_names_stmt(try_block, assigned);
            collect_assigned_names_stmt(catch_block, assigned);
        }
        HirStmt::FunctionDef { body, .. } => {
            for s in body.iter() {
                collect_assigned_names_stmt(s, assigned);
            }
        }
        _ => {}
    }
}

fn collect_assigned_names_expr(expr: &HirExpr, assigned: &mut HashSet<String>) {
    match expr {
        HirExpr::Lambda(_, body, _) => {
            for s in body.iter() {
                collect_assigned_names_stmt(s, assigned);
            }
        }
        HirExpr::StoreVar(name, value) => {
            assigned.insert(name.clone());
            collect_assigned_names_expr(value, assigned);
        }
        HirExpr::Update(target, _, _) => {
            if let HirExpr::LoadVar(name) = target.as_ref() {
                assigned.insert(name.clone());
            }
            collect_assigned_names_expr(target, assigned);
        }
        HirExpr::Call(callee, args, _) => {
            collect_assigned_names_expr(callee, assigned);
            for a in args {
                collect_assigned_names_expr(a, assigned);
            }
        }
        HirExpr::BinaryOp(l, _, r)
        | HirExpr::Index(l, r)
        | HirExpr::Range(l, r, _)
        | HirExpr::SetMember(l, _, r) => {
            collect_assigned_names_expr(l, assigned);
            collect_assigned_names_expr(r, assigned);
        }
        HirExpr::MemberAccess(inner, _)
        | HirExpr::UnaryOp(_, inner)
        | HirExpr::Await(inner)
        | HirExpr::Spawn(inner)
        | HirExpr::Spread(inner)
        | HirExpr::OptionalGet(inner, _)
        | HirExpr::NonNull(inner)
        | HirExpr::Format(inner, _)
        | HirExpr::Borrow(inner, _)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner)
        | HirExpr::Share(inner)
        | HirExpr::Downgrade(inner)
        | HirExpr::Free(inner)
        | HirExpr::Move(inner)
        | HirExpr::Cast(inner, _)
        | HirExpr::AssignTuple(_, inner)
        | HirExpr::AssignObject(_, inner) => collect_assigned_names_expr(inner, assigned),
        HirExpr::MethodCall(obj, _, args) => {
            collect_assigned_names_expr(obj, assigned);
            for a in args {
                collect_assigned_names_expr(a, assigned);
            }
        }
        HirExpr::Match(scrut, arms) => {
            collect_assigned_names_expr(scrut, assigned);
            for (_, arm) in arms {
                collect_assigned_names_expr(arm, assigned);
            }
        }
        HirExpr::ArrayLiteral(elems)
        | HirExpr::TupleLiteral(elems)
        | HirExpr::SetLiteral(elems) => {
            for e in elems {
                collect_assigned_names_expr(e, assigned);
            }
        }
        HirExpr::DictLiteral(entries) => {
            for (k, v) in entries {
                collect_assigned_names_expr(k, assigned);
                collect_assigned_names_expr(v, assigned);
            }
        }
        HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
            for (_, v) in entries {
                collect_assigned_names_expr(v, assigned);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_assigned_names_expr(c, assigned);
            collect_assigned_names_expr(t, assigned);
            collect_assigned_names_expr(e, assigned);
        }
        HirExpr::NewInstance(_, args) => {
            for a in args {
                collect_assigned_names_expr(a, assigned);
            }
        }
        HirExpr::Alloc(_, size) => collect_assigned_names_expr(size, assigned),
        _ => {}
    }
}

fn collect_lambdas_for_boxing(
    stmt: &HirStmt,
    out: &mut Vec<(Vec<(String, Option<HirType>)>, std::sync::Arc<Vec<HirStmt>>)>,
) {
    match stmt {
        HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Throw(e) | HirStmt::Jump(e) => {
            collect_lambdas_for_boxing_expr(e, out);
        }
        HirStmt::Assign { target, value, .. } => {
            collect_lambdas_for_boxing_expr(target, out);
            collect_lambdas_for_boxing_expr(value, out);
        }
        HirStmt::Let { init: Some(e), .. } | HirStmt::LetTuple { init: Some(e), .. } => {
            collect_lambdas_for_boxing_expr(e, out);
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_lambdas_for_boxing_expr(cond, out);
            collect_lambdas_for_boxing(then_branch, out);
            if let Some(e) = else_branch {
                collect_lambdas_for_boxing(e, out);
            }
        }
        HirStmt::While { cond, body, .. } => {
            collect_lambdas_for_boxing_expr(cond, out);
            collect_lambdas_for_boxing(body, out);
        }
        HirStmt::ForIn { iter, body, .. } => {
            collect_lambdas_for_boxing_expr(iter, out);
            collect_lambdas_for_boxing(body, out);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_lambdas_for_boxing(s, out);
            }
        }
        HirStmt::Unsafe(inner) | HirStmt::Defer(inner) | HirStmt::Region { body: inner, .. } => {
            collect_lambdas_for_boxing(inner, out);
        }
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_lambdas_for_boxing(try_block, out);
            collect_lambdas_for_boxing(catch_block, out);
        }
        HirStmt::FunctionDef { body, .. } => {
            for s in body.iter() {
                collect_lambdas_for_boxing(s, out);
            }
        }
        _ => {}
    }
}

fn collect_lambdas_for_boxing_expr(
    expr: &HirExpr,
    out: &mut Vec<(Vec<(String, Option<HirType>)>, std::sync::Arc<Vec<HirStmt>>)>,
) {
    match expr {
        HirExpr::Lambda(params, body, _) => {
            out.push((params.clone(), body.clone()));
            for s in body.iter() {
                collect_lambdas_for_boxing(s, out);
            }
        }
        HirExpr::Call(callee, args, _) => {
            collect_lambdas_for_boxing_expr(callee, out);
            for a in args {
                collect_lambdas_for_boxing_expr(a, out);
            }
        }
        HirExpr::BinaryOp(l, _, r)
        | HirExpr::Index(l, r)
        | HirExpr::Range(l, r, _)
        | HirExpr::SetMember(l, _, r) => {
            collect_lambdas_for_boxing_expr(l, out);
            collect_lambdas_for_boxing_expr(r, out);
        }
        HirExpr::MemberAccess(inner, _)
        | HirExpr::UnaryOp(_, inner)
        | HirExpr::Await(inner)
        | HirExpr::Spawn(inner)
        | HirExpr::Spread(inner)
        | HirExpr::OptionalGet(inner, _)
        | HirExpr::NonNull(inner)
        | HirExpr::Format(inner, _)
        | HirExpr::Borrow(inner, _)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner)
        | HirExpr::Share(inner)
        | HirExpr::Downgrade(inner)
        | HirExpr::Free(inner)
        | HirExpr::Move(inner)
        | HirExpr::Cast(inner, _)
        | HirExpr::StoreVar(_, inner)
        | HirExpr::Update(inner, _, _)
        | HirExpr::AssignTuple(_, inner)
        | HirExpr::AssignObject(_, inner) => collect_lambdas_for_boxing_expr(inner, out),
        HirExpr::MethodCall(obj, _, args) => {
            collect_lambdas_for_boxing_expr(obj, out);
            for a in args {
                collect_lambdas_for_boxing_expr(a, out);
            }
        }
        HirExpr::Match(scrut, arms) => {
            collect_lambdas_for_boxing_expr(scrut, out);
            for (_, arm) in arms {
                collect_lambdas_for_boxing_expr(arm, out);
            }
        }
        HirExpr::ArrayLiteral(elems)
        | HirExpr::TupleLiteral(elems)
        | HirExpr::SetLiteral(elems) => {
            for e in elems {
                collect_lambdas_for_boxing_expr(e, out);
            }
        }
        HirExpr::DictLiteral(entries) => {
            for (k, v) in entries {
                collect_lambdas_for_boxing_expr(k, out);
                collect_lambdas_for_boxing_expr(v, out);
            }
        }
        HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
            for (_, v) in entries {
                collect_lambdas_for_boxing_expr(v, out);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_lambdas_for_boxing_expr(c, out);
            collect_lambdas_for_boxing_expr(t, out);
            collect_lambdas_for_boxing_expr(e, out);
        }
        HirExpr::NewInstance(_, args) => {
            for a in args {
                collect_lambdas_for_boxing_expr(a, out);
            }
        }
        HirExpr::Alloc(_, size) => collect_lambdas_for_boxing_expr(size, out),
        _ => {}
    }
}

fn free_vars_for_boxing(params: &[(String, Option<HirType>)], body: &[HirStmt]) -> HashSet<String> {
    let mut defined: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
    let mut used = HashSet::new();
    for stmt in body {
        collect_free_var_refs_stmt(stmt, &mut defined, &mut used);
    }
    used.into_iter().filter(|v| !defined.contains(v)).collect()
}

fn collect_free_var_refs_stmt(
    stmt: &HirStmt,
    defined: &mut HashSet<String>,
    used: &mut HashSet<String>,
) {
    match stmt {
        HirStmt::Let { name, init, .. } => {
            if let Some(e) = init {
                collect_free_var_refs_expr(e, defined, used);
            }
            defined.insert(name.clone());
        }
        HirStmt::LetTuple { names, init, .. } => {
            if let Some(e) = init {
                collect_free_var_refs_expr(e, defined, used);
            }
            for n in names {
                defined.insert(n.clone());
            }
        }
        HirStmt::Assign { target, value, .. } => {
            collect_free_var_refs_expr(value, defined, used);
            if let HirExpr::LoadVar(name) = target {
                if !defined.contains(name) {
                    used.insert(name.clone());
                }
            } else {
                collect_free_var_refs_expr(target, defined, used);
            }
        }
        HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Throw(e) | HirStmt::Jump(e) => {
            collect_free_var_refs_expr(e, defined, used);
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_free_var_refs_expr(cond, defined, used);
            collect_free_var_refs_stmt(then_branch, defined, used);
            if let Some(e) = else_branch {
                collect_free_var_refs_stmt(e, defined, used);
            }
        }
        HirStmt::While { cond, body, .. } => {
            collect_free_var_refs_expr(cond, defined, used);
            collect_free_var_refs_stmt(body, defined, used);
        }
        HirStmt::ForIn {
            var, iter, body, ..
        } => {
            collect_free_var_refs_expr(iter, defined, used);
            defined.insert(var.clone());
            collect_free_var_refs_stmt(body, defined, used);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_free_var_refs_stmt(s, defined, used);
            }
        }
        HirStmt::Unsafe(inner) | HirStmt::Defer(inner) | HirStmt::Region { body: inner, .. } => {
            collect_free_var_refs_stmt(inner, defined, used);
        }
        HirStmt::TryCatch {
            try_block,
            error_name,
            catch_block,
            ..
        } => {
            collect_free_var_refs_stmt(try_block, defined, used);
            defined.insert(error_name.clone());
            collect_free_var_refs_stmt(catch_block, defined, used);
        }
        _ => {}
    }
}

fn collect_free_var_refs_expr(
    expr: &HirExpr,
    defined: &HashSet<String>,
    used: &mut HashSet<String>,
) {
    match expr {
        HirExpr::LoadVar(name) => {
            if !defined.contains(name) {
                used.insert(name.clone());
            }
        }
        HirExpr::StoreVar(name, value) => {
            if !defined.contains(name) {
                used.insert(name.clone());
            }
            collect_free_var_refs_expr(value, defined, used);
        }
        HirExpr::Lambda(params, body, _) => {
            let mut nested_defined = defined.clone();
            for (n, _) in params {
                nested_defined.insert(n.clone());
            }
            for s in body.iter() {
                collect_free_var_refs_stmt(s, &mut nested_defined, used);
            }
        }
        HirExpr::Call(callee, args, _) => {
            collect_free_var_refs_expr(callee, defined, used);
            for a in args {
                collect_free_var_refs_expr(a, defined, used);
            }
        }
        HirExpr::BinaryOp(l, _, r)
        | HirExpr::Index(l, r)
        | HirExpr::Range(l, r, _)
        | HirExpr::SetMember(l, _, r) => {
            collect_free_var_refs_expr(l, defined, used);
            collect_free_var_refs_expr(r, defined, used);
        }
        HirExpr::MemberAccess(inner, _)
        | HirExpr::UnaryOp(_, inner)
        | HirExpr::Await(inner)
        | HirExpr::Spawn(inner)
        | HirExpr::Spread(inner)
        | HirExpr::OptionalGet(inner, _)
        | HirExpr::NonNull(inner)
        | HirExpr::Format(inner, _)
        | HirExpr::Borrow(inner, _)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner)
        | HirExpr::Share(inner)
        | HirExpr::Downgrade(inner)
        | HirExpr::Free(inner)
        | HirExpr::Move(inner)
        | HirExpr::Cast(inner, _)
        | HirExpr::Update(inner, _, _)
        | HirExpr::AssignTuple(_, inner)
        | HirExpr::AssignObject(_, inner) => collect_free_var_refs_expr(inner, defined, used),
        HirExpr::MethodCall(obj, _, args) => {
            collect_free_var_refs_expr(obj, defined, used);
            for a in args {
                collect_free_var_refs_expr(a, defined, used);
            }
        }
        HirExpr::Match(scrut, arms) => {
            collect_free_var_refs_expr(scrut, defined, used);
            for (_, arm) in arms {
                collect_free_var_refs_expr(arm, defined, used);
            }
        }
        HirExpr::ArrayLiteral(elems)
        | HirExpr::TupleLiteral(elems)
        | HirExpr::SetLiteral(elems) => {
            for e in elems {
                collect_free_var_refs_expr(e, defined, used);
            }
        }
        HirExpr::DictLiteral(entries) => {
            for (k, v) in entries {
                collect_free_var_refs_expr(k, defined, used);
                collect_free_var_refs_expr(v, defined, used);
            }
        }
        HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
            for (_, v) in entries {
                collect_free_var_refs_expr(v, defined, used);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_free_var_refs_expr(c, defined, used);
            collect_free_var_refs_expr(t, defined, used);
            collect_free_var_refs_expr(e, defined, used);
        }
        HirExpr::NewInstance(_, args) => {
            for a in args {
                collect_free_var_refs_expr(a, defined, used);
            }
        }
        HirExpr::Alloc(_, size) => collect_free_var_refs_expr(size, defined, used),
        _ => {}
    }
}

fn fixed_allocation_size(expr: &HirExpr) -> Option<i32> {
    let size = match expr {
        HirExpr::Literal(HirLiteral::Int(value)) => *value,
        HirExpr::Literal(HirLiteral::I64(value)) => i64::from(*value),
        HirExpr::Literal(HirLiteral::U64(value)) => i64::try_from(*value).ok()?,
        HirExpr::Literal(HirLiteral::I32(value)) => i64::from(*value),
        HirExpr::Literal(HirLiteral::U32(value)) => i64::from(*value),
        HirExpr::Literal(HirLiteral::I16(value)) => i64::from(*value),
        HirExpr::Literal(HirLiteral::U16(value)) => i64::from(*value),
        HirExpr::Literal(HirLiteral::I8(value)) => i64::from(*value),
        HirExpr::Literal(HirLiteral::U8(value)) => i64::from(*value),
        _ => return None,
    };
    (1..=4096).contains(&size).then_some(size as i32)
}

/// Conservatively collect local variables whose value may escape the defining
/// block/frame (returned, thrown, captured by a lambda, passed as a call
/// argument, stored into a field/collection/alias, or assigned to a non-local).
/// Variables absent from this set can safely allocate closures/enums under the
/// active `adesh_rt_scope_enter` token and be reclaimed at block/loop exit.
fn compute_escaping_vars(stmts: &[HirStmt]) -> HashSet<String> {
    let mut escaping = HashSet::new();
    for stmt in stmts {
        collect_escaping_in_stmt(stmt, &mut escaping);
    }
    escaping
}

fn collect_escaping_in_stmt(stmt: &HirStmt, out: &mut HashSet<String>) {
    match stmt {
        HirStmt::Return(Some(expr)) | HirStmt::Throw(expr) => {
            collect_all_var_refs_expr(expr, out);
        }
        HirStmt::Let {
            init: Some(expr), ..
        }
        | HirStmt::LetTuple {
            init: Some(expr), ..
        } => {
            // Recurse into sub-expressions without treating an enum/lambda
            // constructor itself as escaping `name`. Only variables referenced
            // inside `expr` (e.g. `let b = a;` or `let c = Some(x);`) escape.
            collect_escaping_in_let_init(expr, out);
        }
        HirStmt::Assign { target, value, .. } => {
            collect_all_var_refs_expr(value, out);
            collect_escaping_in_expr(target, out);
        }
        HirStmt::Expr(expr) => collect_escaping_in_expr(expr, out),
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_escaping_in_expr(cond, out);
            collect_escaping_in_stmt(then_branch, out);
            if let Some(b) = else_branch {
                collect_escaping_in_stmt(b, out);
            }
        }
        HirStmt::While { cond, body } => {
            collect_escaping_in_expr(cond, out);
            collect_escaping_in_stmt(body, out);
        }
        HirStmt::ForIn { iter, body, .. } => {
            collect_all_var_refs_expr(iter, out);
            collect_escaping_in_stmt(body, out);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_escaping_in_stmt(s, out);
            }
        }
        HirStmt::FunctionDef { body, .. } => {
            for s in body.iter() {
                collect_all_var_refs_stmt(s, out);
            }
        }
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_escaping_in_stmt(try_block, out);
            collect_escaping_in_stmt(catch_block, out);
        }
        HirStmt::Defer(body) | HirStmt::Unsafe(body) | HirStmt::Region { body, .. } => {
            collect_escaping_in_stmt(body, out);
        }
        _ => {}
    }
}

fn collect_escaping_in_let_init(expr: &HirExpr, out: &mut HashSet<String>) {
    match expr {
        HirExpr::LoadVar(name) => {
            out.insert(name.clone());
        }
        other => collect_escaping_in_expr(other, out),
    }
}

fn collect_escaping_arg(arg: &HirExpr, out: &mut HashSet<String>) {
    match arg {
        HirExpr::Call(callee, inner_args, _) => {
            collect_escaping_in_expr(callee, out);
            for a in inner_args {
                collect_escaping_arg(a, out);
            }
        }
        HirExpr::MethodCall(recv, _, inner_args) => {
            collect_escaping_in_expr(recv, out);
            for a in inner_args {
                collect_escaping_arg(a, out);
            }
        }
        HirExpr::BinaryOp(l, _, r) | HirExpr::Range(l, r, _) => {
            collect_escaping_in_expr(l, out);
            collect_escaping_in_expr(r, out);
        }
        HirExpr::UnaryOp(_, x) | HirExpr::Cast(x, _) => collect_escaping_arg(x, out),
        other => collect_all_var_refs_expr(other, out),
    }
}

fn collect_escaping_in_expr(expr: &HirExpr, out: &mut HashSet<String>) {
    match expr {
        HirExpr::Lambda(_, body, _) => {
            for s in body.iter() {
                collect_all_var_refs_stmt(s, out);
            }
        }
        HirExpr::Call(callee, args, _) => {
            // Invoking `f(x)` does not escape `f`, only `args`.
            collect_escaping_in_expr(callee, out);
            for arg in args {
                collect_escaping_arg(arg, out);
            }
        }
        HirExpr::MethodCall(recv, _, args) => {
            collect_escaping_in_expr(recv, out);
            for arg in args {
                collect_escaping_arg(arg, out);
            }
        }
        HirExpr::NewInstance(_, args) => {
            for arg in args {
                collect_all_var_refs_expr(arg, out);
            }
        }
        HirExpr::SetMember(obj, _, val) => {
            collect_escaping_in_expr(obj, out);
            collect_all_var_refs_expr(val, out);
        }
        HirExpr::StoreVar(_, val) => {
            collect_all_var_refs_expr(val, out);
        }
        HirExpr::ArrayLiteral(xs) | HirExpr::SetLiteral(xs) | HirExpr::TupleLiteral(xs) => {
            for x in xs {
                collect_all_var_refs_expr(x, out);
            }
        }
        HirExpr::DictLiteral(pairs) => {
            for (k, v) in pairs {
                collect_all_var_refs_expr(k, out);
                collect_all_var_refs_expr(v, out);
            }
        }
        HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
            for (_, v) in fields {
                collect_all_var_refs_expr(v, out);
            }
        }
        HirExpr::Match(scrutinee, arms) => {
            collect_escaping_in_expr(scrutinee, out);
            for (_, arm) in arms {
                collect_escaping_in_expr(arm, out);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_escaping_in_expr(c, out);
            collect_escaping_in_expr(t, out);
            collect_escaping_in_expr(e, out);
        }
        HirExpr::BinaryOp(l, _, r) | HirExpr::Range(l, r, _) => {
            collect_escaping_in_expr(l, out);
            collect_escaping_in_expr(r, out);
        }
        HirExpr::UnaryOp(_, x)
        | HirExpr::Index(x, _)
        | HirExpr::MemberAccess(x, _)
        | HirExpr::OptionalGet(x, _)
        | HirExpr::Format(x, _)
        | HirExpr::NonNull(x)
        | HirExpr::Spread(x)
        | HirExpr::Deref(x)
        | HirExpr::Move(x)
        | HirExpr::Cast(x, _) => collect_escaping_in_expr(x, out),
        HirExpr::Share(x)
        | HirExpr::Downgrade(x)
        | HirExpr::Borrow(x, _)
        | HirExpr::BorrowImmut(x)
        | HirExpr::BorrowMut(x)
        | HirExpr::Await(x)
        | HirExpr::Spawn(x)
        | HirExpr::Alloc(_, x)
        | HirExpr::Free(x) => collect_all_var_refs_expr(x, out),
        HirExpr::LoadVar(_) | HirExpr::Literal(_) | HirExpr::This | HirExpr::Super => {}
        HirExpr::AssignTuple(_, val) | HirExpr::AssignObject(_, val) => {
            collect_all_var_refs_expr(val, out)
        }
        HirExpr::Update(x, _, _) => collect_escaping_in_expr(x, out),
    }
}

fn collect_all_var_refs_stmt(stmt: &HirStmt, out: &mut HashSet<String>) {
    collect_fn_var_refs_stmt(stmt, true, out);
}

fn collect_all_var_refs_expr(expr: &HirExpr, out: &mut HashSet<String>) {
    collect_fn_var_refs_expr(expr, true, out);
}

fn collect_fn_var_refs_expr(expr: &HirExpr, in_fn: bool, out: &mut HashSet<String>) {
    let mut e = |x: &HirExpr| collect_fn_var_refs_expr(x, in_fn, out);
    match expr {
        HirExpr::LoadVar(n) => {
            if in_fn {
                out.insert(n.clone());
            }
        }
        HirExpr::StoreVar(n, v) => {
            if in_fn {
                out.insert(n.clone());
            }
            collect_fn_var_refs_expr(v, in_fn, out);
        }
        HirExpr::AssignTuple(names, v) => {
            if in_fn {
                out.extend(names.iter().cloned());
            }
            collect_fn_var_refs_expr(v, in_fn, out);
        }
        HirExpr::AssignObject(pairs, v) => {
            if in_fn {
                for (k, alias) in pairs {
                    out.insert(alias.clone().unwrap_or_else(|| k.clone()));
                }
            }
            collect_fn_var_refs_expr(v, in_fn, out);
        }
        HirExpr::Literal(_) | HirExpr::This | HirExpr::Super => {}
        HirExpr::BinaryOp(l, _, r) | HirExpr::Index(l, r) | HirExpr::Range(l, r, _) => {
            e(l);
            e(r);
        }
        HirExpr::SetMember(l, _, r) => {
            e(l);
            e(r);
        }
        HirExpr::Conditional(a, b, c) => {
            e(a);
            e(b);
            e(c);
        }
        HirExpr::Call(c, args, _) => {
            e(c);
            args.iter().for_each(e);
        }
        HirExpr::MethodCall(t, _, args) => {
            e(t);
            args.iter().for_each(e);
        }
        HirExpr::NewInstance(_, args)
        | HirExpr::ArrayLiteral(args)
        | HirExpr::SetLiteral(args)
        | HirExpr::TupleLiteral(args) => args.iter().for_each(e),
        HirExpr::DictLiteral(kv) => {
            for (k, v) in kv {
                e(k);
                e(v);
            }
        }
        HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
            for (_, v) in entries {
                e(v);
            }
        }
        HirExpr::Match(scrut, arms) => {
            e(scrut);
            for (_, v) in arms {
                e(v);
            }
        }
        HirExpr::Lambda(_, body, _) => collect_fn_var_refs_stmts(body, true, out),
        HirExpr::UnaryOp(_, x)
        | HirExpr::MemberAccess(x, _)
        | HirExpr::OptionalGet(x, _)
        | HirExpr::Await(x)
        | HirExpr::Spawn(x)
        | HirExpr::Spread(x)
        | HirExpr::NonNull(x)
        | HirExpr::Update(x, _, _)
        | HirExpr::Format(x, _)
        | HirExpr::Borrow(x, _)
        | HirExpr::BorrowImmut(x)
        | HirExpr::BorrowMut(x)
        | HirExpr::Deref(x)
        | HirExpr::Share(x)
        | HirExpr::Downgrade(x)
        | HirExpr::Alloc(_, x)
        | HirExpr::Free(x)
        | HirExpr::Move(x)
        | HirExpr::Cast(x, _) => e(x),
    }
}

/// Collect rest-parameter functions declared as *statements* (fn statements,
/// extends, inline classes) into the module-wide rest map: name -> fixed
/// (non-rest) parameter count.
fn collect_stmt_rest_functions(stmts: &[HirStmt], rest: &mut HashMap<String, usize>) {
    for s in stmts {
        match s {
            HirStmt::FunctionDef { name, params, .. } => {
                if let Some((last, _, _)) = params.last()
                    && last.starts_with("...")
                {
                    rest.insert(name.clone(), params.len() - 1);
                }
            }
            HirStmt::Extend {
                target, methods, ..
            } => {
                for m in methods {
                    if let Some((last, _, _)) = m.params.last()
                        && last.starts_with("...")
                    {
                        let method = extend_method_function(target, m);
                        rest.insert(method.name, method.params.len() - 1);
                    }
                }
            }
            HirStmt::ClassDef(cls) => {
                for m in cls.methods.iter().chain(cls.static_methods.iter()) {
                    if let Some((last, _)) = m.params.last()
                        && last.starts_with("...")
                    {
                        rest.insert(format!("{}_{}", cls.name, m.name), m.params.len() - 1);
                    }
                }
            }
            HirStmt::Block(inner) => collect_stmt_rest_functions(inner, rest),
            _ => {}
        }
    }
}

fn find_module_file(path: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let p = Path::new(path);
    let mut candidates = Vec::new();

    if let Some(base) = base_dir {
        candidates.push(base.join(p));
        if p.extension().is_none() {
            candidates.push(base.join(format!("{}.adesh", path)));
            candidates.push(base.join(format!("{}.adl", path)));
        }
    }
    candidates.push(p.to_path_buf());
    if p.extension().is_none() {
        candidates.push(PathBuf::from(format!("{}.adesh", path)));
        candidates.push(PathBuf::from(format!("{}.adl", path)));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(p));
        if p.extension().is_none() {
            candidates.push(cwd.join(format!("{}.adesh", path)));
            candidates.push(cwd.join(format!("{}.adl", path)));
        }
    }

    for c in candidates {
        if c.exists() && c.is_file() {
            return Some(c);
        }
    }
    None
}

/// Load an imported module through the same mandatory gates as the main
/// module: decorator compile-time phases (they generate code), the RAII
/// transformation (it injects scope-exit cleanup), and compile-time memory
/// safety on the resulting HIR. Imported modules previously bypassed these
/// gates entirely, silently compiling without the injected cleanup the main
/// module receives.
fn load_imported_module_hir(src: &str, file_path: &Path) -> Result<HirModule, String> {
    use crate::parsing::hir_lower::ast_to_hir;
    use crate::parsing::lexer::Lexer;
    use crate::parsing::parser::Parser;

    let tokens = Lexer::new(src)
        .tokenize()
        .map_err(|e| format!("lex failed: {e:?}"))?;
    let mut parser = Parser::new(tokens, Some(file_path.to_string_lossy().to_string()));
    let mut ast = parser
        .parse_program()
        .map_err(|e| format!("parse failed: {e:?}"))?;
    crate::parsing::decorator_compile::execute_compile_time_phases(&mut ast)
        .map_err(|e| format!("decorator phase failed: {e:?}"))?;
    let ast = crate::memory::raii::transform_ast_with_raii(ast);
    let hir = ast_to_hir(&ast, true).map_err(|e| format!("HIR lowering failed: {e:?}"))?;
    crate::parsing::compile_time_memory_safety::check_memory_safety_compile_time_in(
        &hir,
        Some(&file_path.to_string_lossy()),
    )
    .map_err(|e| format!("memory safety failed: {e:?}"))?;
    Ok(hir)
}

/// Load a shipped `.adesh` stdlib the same way Cranelift does: decorator
/// phases + HIR, but without RAII rewrite / memory-safety gates that reject
/// long-standing stdlib sources the interpreter already executes.
fn load_embedded_stdlib_hir(src: &str, canon: &str) -> Result<HirModule, String> {
    use crate::parsing::hir_lower::ast_to_hir;
    use crate::parsing::lexer::Lexer;
    use crate::parsing::parser::Parser;

    let tokens = Lexer::new(src)
        .tokenize()
        .map_err(|e| format!("lex failed: {e:?}"))?;
    let mut parser = Parser::new(tokens, Some(canon.to_string()));
    let mut ast = parser
        .parse_program()
        .map_err(|e| format!("parse failed: {e:?}"))?;
    crate::parsing::decorator_compile::execute_compile_time_phases(&mut ast)
        .map_err(|e| format!("decorator phase failed: {e:?}"))?;
    ast_to_hir(&ast, false).map_err(|e| format!("HIR lowering failed: {e:?}"))
}

/// True when `stmt` is solely `main();` / `main()` — the common script trailer
/// that must not be inlined into the body of `fn main` itself.
fn is_bare_main_invocation(stmt: &HirStmt) -> bool {
    match stmt {
        HirStmt::Expr(HirExpr::Call(callee, args, _)) if args.is_empty() => {
            matches!(callee.as_ref(), HirExpr::LoadVar(name) if name == "main")
        }
        _ => false,
    }
}

fn resolve_hir_module_imports(
    hir: &mut HirModule,
    base_dir: Option<&Path>,
    module_aliases: &mut HashSet<String>,
    stdlib_aliases: &mut HashMap<String, NativeStdlibModule>,
    async_stdlib_aliases: &mut HashSet<String>,
    stdlib_named_fns: &mut HashMap<String, (NativeStdlibModule, String)>,
    oop_named_members: &mut HashMap<String, (NativeStdlibModule, String)>,
    diagnostics: &Diagnostics,
    visited: &mut HashSet<PathBuf>,
) {
    let mut retained_stmts = Vec::new();
    let original_stmts = std::mem::take(&mut hir.statements);

    for stmt in original_stmts {
        match stmt {
            HirStmt::Import {
                ref path,
                ref alias,
            }
            | HirStmt::ImportDefault {
                ref path,
                ref alias,
            } => {
                match classify_stdlib_module(path) {
                    Ok(Some(stdlib_mod)) => {
                        if let Some((canon, src)) = embedded_stdlib_adesh(stdlib_mod) {
                            let synth = PathBuf::from(format!("/__adesh_stdlib__/{canon}.adesh"));
                            if visited.insert(synth.clone()) {
                                match load_embedded_stdlib_hir(src, canon) {
                                    Ok(mut imported_hir) => {
                                        resolve_hir_module_imports(
                                            &mut imported_hir,
                                            None,
                                            module_aliases,
                                            stdlib_aliases,
                                            async_stdlib_aliases,
                                            stdlib_named_fns,
                                            oop_named_members,
                                            diagnostics,
                                            visited,
                                        );
                                        let class_names: HashSet<String> = imported_hir
                                            .classes
                                            .iter()
                                            .map(|c| c.name.clone())
                                            .collect();
                                        // When `import Path` aliases the class itself,
                                        // static methods (`Path.new`) resolve via the
                                        // class — do not also mark it a module alias
                                        // (that would call the wrong bare `new`).
                                        if !class_names.contains(alias) {
                                            module_aliases.insert(alias.clone());
                                        }
                                        // Path.adesh uses bare `fs.exists` — inject the
                                        // FS NativeFn namespace like the interpreter does.
                                        if matches!(
                                            stdlib_mod,
                                            NativeStdlibModule::Path | NativeStdlibModule::Env
                                        ) {
                                            stdlib_aliases
                                                .insert("fs".to_string(), NativeStdlibModule::Fs);
                                            stdlib_aliases
                                                .insert("FS".to_string(), NativeStdlibModule::Fs);
                                        }
                                        hir.functions.extend(imported_hir.functions);
                                        hir.classes.extend(imported_hir.classes);
                                        hir.enums.extend(imported_hir.enums);
                                        for s in imported_hir.statements {
                                            if !is_bare_main_invocation(&s) {
                                                retained_stmts.push(s);
                                            }
                                        }
                                    }
                                    Err(why) => {
                                        diagnostics.borrow_mut().push(format!(
                                            "import of embedded stdlib \"{path}\" ({canon}): {why}"
                                        ));
                                    }
                                }
                            } else if !hir.classes.iter().any(|c| &c.name == alias) {
                                // Already inlined; only add module alias when needed.
                                module_aliases.insert(alias.clone());
                            }
                            // Intentionally NOT in stdlib_aliases — class/module HIR owns API.
                            continue;
                        }
                        stdlib_aliases.insert(alias.clone(), stdlib_mod);
                        if path.starts_with("std:") || path.starts_with("std::") {
                            async_stdlib_aliases.insert(alias.clone());
                        }
                        continue;
                    }
                    Err(msg) => {
                        diagnostics.borrow_mut().push(msg);
                        continue;
                    }
                    Ok(None) => {}
                }
                if let Some(file_path) = find_module_file(path, base_dir) {
                    let can_path = file_path
                        .canonicalize()
                        .unwrap_or_else(|_| file_path.clone());
                    module_aliases.insert(alias.clone());
                    if let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
                        module_aliases.insert(stem.to_string());
                    }
                    if visited.insert(can_path) {
                        let loaded = std::fs::read_to_string(&file_path)
                            .map_err(|e| format!("read failed: {e}"))
                            .and_then(|src| load_imported_module_hir(&src, &file_path));
                        match loaded {
                            Ok(mut imported_hir) => {
                                resolve_hir_module_imports(
                                    &mut imported_hir,
                                    file_path.parent(),
                                    module_aliases,
                                    stdlib_aliases,
                                    async_stdlib_aliases,
                                    stdlib_named_fns,
                                    oop_named_members,
                                    diagnostics,
                                    visited,
                                );
                                hir.functions.extend(imported_hir.functions);
                                hir.classes.extend(imported_hir.classes);
                                hir.enums.extend(imported_hir.enums);
                                retained_stmts.extend(imported_hir.statements);
                            }
                            Err(why) => {
                                diagnostics.borrow_mut().push(format!(
                                    "import of \"{}\" ({}): {}",
                                    path,
                                    file_path.display(),
                                    why
                                ));
                            }
                        }
                    }
                } else {
                    retained_stmts.push(stmt);
                }
            }
            HirStmt::ImportNames {
                ref path,
                ref names,
            } => {
                match classify_stdlib_module(path) {
                    Ok(Some(stdlib_mod)) => {
                        if let Some((canon, src)) = embedded_stdlib_adesh(stdlib_mod) {
                            let synth = PathBuf::from(format!("/__adesh_stdlib__/{canon}.adesh"));
                            if visited.insert(synth.clone()) {
                                match load_embedded_stdlib_hir(src, canon) {
                                    Ok(mut imported_hir) => {
                                        resolve_hir_module_imports(
                                            &mut imported_hir,
                                            None,
                                            module_aliases,
                                            stdlib_aliases,
                                            async_stdlib_aliases,
                                            stdlib_named_fns,
                                            oop_named_members,
                                            diagnostics,
                                            visited,
                                        );
                                        if matches!(
                                            stdlib_mod,
                                            NativeStdlibModule::Path | NativeStdlibModule::Env
                                        ) {
                                            stdlib_aliases
                                                .insert("fs".to_string(), NativeStdlibModule::Fs);
                                            stdlib_aliases
                                                .insert("FS".to_string(), NativeStdlibModule::Fs);
                                        }
                                        hir.functions.extend(imported_hir.functions);
                                        hir.classes.extend(imported_hir.classes);
                                        hir.enums.extend(imported_hir.enums);
                                        for s in imported_hir.statements {
                                            if !is_bare_main_invocation(&s) {
                                                retained_stmts.push(s);
                                            }
                                        }
                                        for name in names {
                                            let _ = name;
                                        }
                                    }
                                    Err(why) => {
                                        diagnostics.borrow_mut().push(format!(
                                            "import of embedded stdlib \"{path}\" ({canon}): {why}"
                                        ));
                                    }
                                }
                            }
                            continue;
                        }
                        let is_std = path.starts_with("std:") || path.starts_with("std::");
                        for name in names {
                            if is_std
                                && stdlib_mod != NativeStdlibModule::Url
                                && stdlib_call_spec(stdlib_mod, name, None).is_some()
                            {
                                stdlib_named_fns.insert(name.clone(), (stdlib_mod, name.clone()));
                            } else if stdlib_module_init_symbol(stdlib_mod).is_some() {
                                oop_named_members.insert(name.clone(), (stdlib_mod, name.clone()));
                            } else if stdlib_call_spec(stdlib_mod, name, None).is_some() {
                                stdlib_named_fns.insert(name.clone(), (stdlib_mod, name.clone()));
                            } else {
                                diagnostics.borrow_mut().push(format!(
                                    "native standard library module \"{path}\" has no function \"{name}\""
                                ));
                            }
                        }
                        continue;
                    }
                    Err(msg) => {
                        diagnostics.borrow_mut().push(msg);
                        continue;
                    }
                    Ok(None) => {}
                }
                if let Some(file_path) = find_module_file(path, base_dir) {
                    let can_path = file_path
                        .canonicalize()
                        .unwrap_or_else(|_| file_path.clone());
                    if let Some(stem) = Path::new(path).file_stem().and_then(|s| s.to_str()) {
                        module_aliases.insert(stem.to_string());
                    }
                    if visited.insert(can_path) {
                        let loaded = std::fs::read_to_string(&file_path)
                            .map_err(|e| format!("read failed: {e}"))
                            .and_then(|src| load_imported_module_hir(&src, &file_path));
                        match loaded {
                            Ok(mut imported_hir) => {
                                resolve_hir_module_imports(
                                    &mut imported_hir,
                                    file_path.parent(),
                                    module_aliases,
                                    stdlib_aliases,
                                    async_stdlib_aliases,
                                    stdlib_named_fns,
                                    oop_named_members,
                                    diagnostics,
                                    visited,
                                );
                                hir.functions.extend(imported_hir.functions);
                                hir.classes.extend(imported_hir.classes);
                                hir.enums.extend(imported_hir.enums);
                                retained_stmts.extend(imported_hir.statements);
                            }
                            Err(why) => {
                                diagnostics.borrow_mut().push(format!(
                                    "import of \"{}\" ({}): {}",
                                    path,
                                    file_path.display(),
                                    why
                                ));
                            }
                        }
                    }
                } else {
                    retained_stmts.push(stmt);
                }
            }
            other => retained_stmts.push(other),
        }
    }

    hir.statements = retained_stmts;
}

/// Lower entire HirModule to NativeModule.
pub fn lower_hir_module(
    hir: &HirModule,
    target: &TargetDescriptor,
) -> Result<NativeModule, NativeLoweringError> {
    lower_hir_module_with_base(hir, target, None)
}

/// Lower entire HirModule to NativeModule for in-memory Native JIT execution
/// (cooperative exception checks instead of linked DWARF `.eh_frame` unwinding).
pub fn lower_hir_module_for_jit(
    hir: &HirModule,
    target: &TargetDescriptor,
) -> Result<NativeModule, NativeLoweringError> {
    lower_hir_module_internal(hir, target, None, false)
}

/// Lower entire HirModule to NativeModule with an optional base search directory for imports.
pub fn lower_hir_module_with_base(
    hir: &HirModule,
    target: &TargetDescriptor,
    base_dir: Option<&Path>,
) -> Result<NativeModule, NativeLoweringError> {
    lower_hir_module_internal(hir, target, base_dir, true)
}

fn hir_has_imports(hir: &HirModule) -> bool {
    hir.statements.iter().any(|s| {
        matches!(
            s,
            HirStmt::Import { .. } | HirStmt::ImportDefault { .. } | HirStmt::ImportNames { .. }
        )
    })
}

fn lower_hir_module_internal(
    hir: &HirModule,
    target: &TargetDescriptor,
    base_dir: Option<&Path>,
    enable_native_unwind: bool,
) -> Result<NativeModule, NativeLoweringError> {
    let diagnostics = Diagnostics::default();
    let mut module_aliases = HashSet::new();
    let mut stdlib_aliases = HashMap::new();
    let mut async_stdlib_aliases = HashSet::new();
    let mut stdlib_named_fns = HashMap::new();
    let mut oop_named_members = HashMap::new();
    let mut visited = HashSet::new();

    let resolved_hir_cow: std::borrow::Cow<'_, HirModule> = if hir_has_imports(hir) {
        let mut resolved = hir.clone();
        resolve_hir_module_imports(
            &mut resolved,
            base_dir,
            &mut module_aliases,
            &mut stdlib_aliases,
            &mut async_stdlib_aliases,
            &mut stdlib_named_fns,
            &mut oop_named_members,
            &diagnostics,
            &mut visited,
        );
        std::borrow::Cow::Owned(resolved)
    } else {
        std::borrow::Cow::Borrowed(hir)
    };
    let hir = resolved_hir_cow.as_ref();
    if enable_native_unwind || cfg!(debug_assertions) {
        if let Err(type_errs) = crate::parsing::hir_type_verify::verify_hir_module(hir) {
            let mut diag = diagnostics.borrow_mut();
            for err in type_errs {
                diag.push(err.to_string());
            }
        }
    }
    let mut module = NativeModule::new("main_module");

    // Materialize top-level classes (hir.classes) as ClassDef statements so
    // their methods actually get lowered. Previously only ClassDef *statements*
    // were handled, so methods of top-level classes never reached codegen and
    // any call to them failed at link time.
    let has_fn_main = hir.functions.iter().any(|f| f.name == "main");
    let owned: Option<HirModule> = if !hir.classes.is_empty() {
        let mut m = hir.clone();
        let class_stmts: Vec<HirStmt> = m
            .classes
            .iter()
            .map(|cls| HirStmt::ClassDef(cls.clone()))
            .collect();
        let mut body = class_stmts;
        body.append(&mut m.statements);
        m.statements = body;
        Some(m)
    } else {
        None
    };
    let hir = owned.as_ref().unwrap_or(hir);

    let mut fn_signatures = HashMap::new();
    let mut foreign_param_types: HashMap<String, Vec<HirType>> = HashMap::new();
    let mut foreign_variadic: HashSet<String> = HashSet::new();
    // Only structs referenced in `extern` C-ABI signatures use raw POD
    // register/stack layouts; native Adesh structs use `StructLiteral`
    // runtime object handles (`aot_make_object` / `aot_get_prop`).
    let mut extern_struct_names: HashSet<&str> = HashSet::new();
    for ext in &hir.externs {
        for (_, pty) in &ext.params {
            if let HirType::Class(sname) = pty {
                extern_struct_names.insert(sname.as_str());
            }
        }
        if let HirType::Class(sname) = &ext.ret_type {
            extern_struct_names.insert(sname.as_str());
        }
    }
    let mut struct_fields: HashMap<String, HashMap<String, HirType>> = HashMap::new();
    for st in &hir.structs {
        let mut fmap = HashMap::new();
        for (fname, fty) in &st.fields {
            fmap.insert(fname.clone(), fty.clone());
        }
        struct_fields.insert(st.name.clone(), fmap);
    }
    let mut pod_layouts: HashMap<String, PodLayout> = HashMap::new();
    for st in &hir.structs {
        if !extern_struct_names.contains(st.name.as_str()) {
            continue;
        }
        match build_pod_layout(&st.name, &st.fields) {
            Ok(layout) => {
                pod_layouts.insert(st.name.clone(), layout);
            }
            Err(msg) => diagnostics.borrow_mut().push(msg),
        }
    }
    let mut async_functions: HashSet<String> = HashSet::new();
    for f in &hir.functions {
        let param_tys = f
            .params
            .iter()
            .map(|(_, ty, _)| ty.clone().unwrap_or(HirType::Int))
            .collect();
        let raw_ret = sig_ret_type(&f.ret_type, &f.body);
        let sig_ret = if f.is_async {
            async_functions.insert(f.name.clone());
            Some(HirType::Promise(Box::new(raw_ret.unwrap_or(HirType::Int))))
        } else {
            raw_ret
        };
        fn_signatures.insert(f.name.clone(), (param_tys, sig_ret));
    }
    // Phase 18: retain `extern` decls as imports with C-ABI signatures.
    for ext in &hir.externs {
        let abi = ext.abi.trim();
        let abi_ok = matches!(
            abi.to_ascii_lowercase().as_str(),
            "c" | "sysv" | "systemv" | "cdecl"
        );
        if !abi_ok {
            diagnostics.borrow_mut().push(format!(
                "extern \"{}\" fn {} — native lowering only supports C-family ABIs \
                 (\"C\" / \"SysV\"); refused",
                ext.abi, ext.name
            ));
            continue;
        }
        if fn_signatures.contains_key(&ext.name) {
            diagnostics.borrow_mut().push(format!(
                "extern fn `{}` conflicts with a defined function of the same name",
                ext.name
            ));
            continue;
        }
        let param_tys: Vec<HirType> = ext.params.iter().map(|(_, ty)| ty.clone()).collect();
        for (pname, pty) in &ext.params {
            if let HirType::Class(sname) = pty {
                let max_bits = match target.architecture {
                    Architecture::I8086 => 16,
                    Architecture::X86 => 32,
                    _ => 64,
                };
                match pod_layouts.get(sname) {
                    Some(layout) if layout.size_bits <= max_bits => {}
                    Some(_) => {
                        diagnostics.borrow_mut().push(format!(
                            "extern fn `{}` parameter `{pname}` is struct `{sname}` larger \
                             than {} bytes — target ABI value-struct passing is limited to {}-byte scalars; pass a pointer or smaller struct",
                            ext.name,
                            max_bits / 8,
                            max_bits / 8
                        ));
                    }
                    None => {
                        diagnostics.borrow_mut().push(format!(
                            "extern fn `{}` parameter `{pname}` is unknown struct `{sname}` — \
                             declare `struct {sname} {{ ... }}` with scalar fields (≤8 bytes)",
                            ext.name
                        ));
                    }
                }
            }
        }
        let ret = if matches!(ext.ret_type, HirType::Null) {
            None
        } else {
            Some(ext.ret_type.clone())
        };
        if let HirType::Class(sname) = &ext.ret_type {
            if !pod_layouts.contains_key(sname) {
                diagnostics.borrow_mut().push(format!(
                    "extern fn `{}` returns unknown struct `{sname}` — declare \
                     `struct {sname} {{ ... }}` with scalar fields (≤256 bytes)",
                    ext.name
                ));
            }
        }
        foreign_param_types.insert(ext.name.clone(), param_tys.clone());
        if ext.is_variadic {
            foreign_variadic.insert(ext.name.clone());
        }
        fn_signatures.insert(ext.name.clone(), (param_tys, ret));
        if !module.imports.contains(&ext.name) {
            module.imports.push(ext.name.clone());
        }
    }
    // Class methods lower as `Class_method` module functions: register their
    // signatures up front so sibling method calls resolve float args/returns.
    for cls in &hir.classes {
        for m in cls.methods.iter().chain(cls.static_methods.iter()) {
            let param_tys: Vec<HirType> = m
                .params
                .iter()
                .map(|(_, ty)| ty.clone().unwrap_or(HirType::Int))
                .collect();
            fn_signatures.insert(
                format!("{}_{}", cls.name, m.name),
                (param_tys, sig_ret_type(&m.ret_type, &m.body)),
            );
        }
    }
    // Nested function definitions (fn statements, extends, inline classes)
    // participate in the same signature map.
    collect_stmt_signatures(&hir.statements, &mut fn_signatures, &struct_fields);

    // Rest-parameter functions: name -> fixed (non-rest) param count. Call
    // sites pack extra arguments into a rest array matching the callee ABI.
    let mut rest_functions: HashMap<String, usize> = HashMap::new();
    for f in &hir.functions {
        if let Some((last, _, _)) = f.params.last()
            && last.starts_with("...")
        {
            rest_functions.insert(f.name.clone(), f.params.len() - 1);
        }
    }
    for cls in &hir.classes {
        for m in cls.methods.iter().chain(cls.static_methods.iter()) {
            if let Some((last, _)) = m.params.last()
                && last.starts_with("...")
            {
                rest_functions.insert(format!("{}_{}", cls.name, m.name), m.params.len() - 1);
            }
        }
    }
    collect_stmt_rest_functions(&hir.statements, &mut rest_functions);

    let mut variant_tags = default_variant_tags();
    for (enum_idx, e) in hir.enums.iter().enumerate() {
        for (i, (var_name, var_type)) in e.variants.iter().enumerate() {
            let has_payload = var_type.is_some();
            let tag = (enum_idx as i64 + 3) * 1000 + i as i64;
            let qualified = format!("{}::{}", e.name, var_name);
            let dotted = format!("{}.{}", e.name, var_name);
            variant_tags.insert(qualified, (tag, has_payload));
            variant_tags.insert(dotted, (tag, has_payload));
            variant_tags
                .entry(var_name.clone())
                .or_insert((tag, has_payload));
        }
    }

    // Top-level `let`s that functions reference live in `.data` so main and
    // functions share one storage location. `thread_local let` always lands in
    // `.tls` (Phase 18). Types are inferred up front because functions lower
    // before main.
    let mut fn_refs = HashSet::new();
    for f in &hir.functions {
        collect_fn_var_refs_stmts(&f.body, f.name != "main", &mut fn_refs);
    }
    collect_fn_var_refs_stmts(&hir.statements, false, &mut fn_refs);
    let mut globals: HashMap<String, (String, Option<HirType>, bool)> = HashMap::new();
    {
        let mut scratch_func = MachineFunction::new("__globals_scratch");
        let mut scratch_module = NativeModule::new("__globals_scratch");
        let mut scratch = FunctionLoweringContext::with_signatures(
            &mut scratch_func,
            &mut scratch_module,
            target,
            None,
            fn_signatures.clone(),
            variant_tags.clone(),
        );
        scratch.diagnostics = diagnostics.clone();
        for stmt in &hir.statements {
            if let HirStmt::Let { name, ty, init, .. } = stmt {
                let inferred = scratch.natural_global_type(
                    ty.clone()
                        .or_else(|| init.as_ref().and_then(|e| scratch.infer_expr_type(e))),
                    init.as_ref(),
                );
                if target.architecture == Architecture::X86 && is_f32_type(inferred.as_ref()) {
                    scratch.unsupported(format!(
                        "32-bit float (`f32`) global `{name}` on i686 (only `f64` is supported)"
                    ));
                }
                scratch
                    .local_vars
                    .insert(name.clone(), (0, inferred.clone()));
                if fn_refs.contains(name) {
                    let sym = format!("__adesh_global_{}", name);
                    globals.insert(name.clone(), (sym, inferred, false));
                }
            }
        }
        // Thread-local bindings are always promoted (even if only main reads
        // them) so the TLS image exists for the dynamic loader.
        for tls in &hir.tls_vars {
            let inferred = scratch.natural_global_type(
                tls.ty
                    .clone()
                    .or_else(|| tls.init.as_ref().and_then(|e| scratch.infer_expr_type(e))),
                tls.init.as_ref(),
            );
            if !target.arch_descriptor().runtime_capabilities.tls {
                scratch.unsupported(format!(
                    "`thread_local let {}` (TLS is unsupported on target `{}`)",
                    tls.name,
                    target.triple_string()
                ));
            }
            if target.architecture == Architecture::X86 {
                if FunctionLoweringContext::is_wide_integer_type(inferred.as_ref()) {
                    scratch.unsupported(format!(
                        "64-bit integer `thread_local let {}` on i686",
                        tls.name
                    ));
                }
                if is_f32_type(inferred.as_ref()) {
                    scratch.unsupported(format!(
                        "32-bit float (`f32`) `thread_local let {}` on i686 (only `f64` is supported)",
                        tls.name
                    ));
                }
            }
            scratch
                .local_vars
                .insert(tls.name.clone(), (0, inferred.clone()));
            let sym = format!("__adesh_tls_{}", tls.name);
            let init_bytes = tls_init_bytes(tls.init.as_ref());
            module.tls_sections.push((sym.clone(), init_bytes));
            globals.insert(tls.name.clone(), (sym, inferred, true));
        }
    }
    let mut data_syms: Vec<String> = globals
        .values()
        .filter(|(_, _, is_tls)| !*is_tls)
        .map(|(sym, _, _)| sym.clone())
        .collect();
    data_syms.sort();
    for sym in data_syms {
        module.data_sections.push((sym, vec![0u8; 8]));
    }
    let mut class_parents = HashMap::new();
    let mut method_owners: HashMap<String, Vec<String>> = HashMap::new();
    let mut class_fields: HashMap<String, Vec<(String, Option<HirExpr>)>> = HashMap::new();
    collect_class_info(
        &hir.statements,
        &mut class_parents,
        &mut method_owners,
        &mut class_fields,
    );
    let class_depth = |name: &str| {
        let mut name = name.to_string();
        let mut depth = 0;
        while let Some(parent) = class_parents.get(&name) {
            depth += 1;
            if depth > 256 {
                break;
            }
            name = parent.clone();
        }
        depth
    };
    for owners in method_owners.values_mut() {
        owners.sort_by(|a, b| class_depth(b).cmp(&class_depth(a)).then_with(|| a.cmp(b)));
        owners.dedup();
    }
    let scope = std::rc::Rc::new(ModuleScope {
        globals,
        class_parents,
        class_fields,
        method_owners,
        enable_native_unwind,
        stdlib_aliases,
        async_stdlib_aliases,
        stdlib_named_fns,
        oop_named_members,
        struct_fields,
        async_functions,
        non_throwing_functions: super::throw_analysis::non_throwing_functions(hir),
    });

    // Top-level statements run as prologue of `fn main`. Skip a bare
    // `main();` call — scripts often end with that for the Interpreter, and
    // injecting it into `main` itself would recurse until the stack overflows
    // under the adesh native JIT / AOT entry path.
    let main_init_stmts: Vec<HirStmt> = hir
        .statements
        .iter()
        .filter(|stmt| !is_bare_main_invocation(stmt))
        .cloned()
        .collect();

    // Lower user functions
    for hir_func in &hir.functions {
        let init_stmts: &[HirStmt] = if hir_func.name == "main" {
            &main_init_stmts
        } else {
            &[]
        };
        lower_hir_function_inner(
            hir_func,
            &mut module,
            target,
            &fn_signatures,
            &variant_tags,
            &module_aliases,
            &diagnostics,
            HashSet::new(),
            &rest_functions,
            &foreign_param_types,
            &foreign_variadic,
            &pod_layouts,
            &scope,
            init_stmts,
        );
    }

    // If top-level statements exist (and no explicit `fn main`), lower them into `main`
    if !has_fn_main && !hir.statements.is_empty() {
        let mut main_func = MachineFunction::new("main");
        main_func.is_exported = true;
        {
            let mut ctx = FunctionLoweringContext::with_signatures(
                &mut main_func,
                &mut module,
                target,
                None,
                fn_signatures.clone(),
                variant_tags.clone(),
            );
            ctx.module_aliases = module_aliases.clone();
            ctx.diagnostics = diagnostics.clone();
            ctx.rest_functions = rest_functions.clone();
            ctx.foreign_param_types = foreign_param_types.clone();
            ctx.foreign_variadic = foreign_variadic.clone();
            ctx.pod_layouts = pod_layouts.clone();
            ctx.scope = scope.clone();
            ctx.escaping_vars = compute_escaping_vars(&hir.statements);
            ctx.boxed_vars = compute_boxed_vars(&hir.statements);
            ctx.enter_tracked_scope();
            for stmt in &hir.statements {
                match stmt {
                    HirStmt::Let { name, ty, init, .. } if ctx.global_for(name).is_some() => {
                        let (sym, _, is_tls) = ctx.global_for(name).expect("checked above");
                        if let Some(expr) = init {
                            let vreg = ctx.lower_expression(expr);
                            let vreg = ctx.coerce_to_declared_float(ty.as_ref(), expr, vreg);
                            let src_ty =
                                ctx.normalize_target_int_type(expr, ctx.infer_expr_type(expr));
                            let vreg =
                                ctx.widen_to_32_if_needed(vreg, src_ty.as_ref(), ty.as_ref());
                            ctx.emit_global_store(&sym, vreg, is_tls);
                        }
                    }
                    _ => {
                        ctx.lower_statement(stmt);
                        ctx.emit_uncaught_exception_exit();
                    }
                }
            }
            let last_is_ret = ctx
                .func
                .blocks
                .last()
                .and_then(|b| b.instructions.last())
                .map_or(false, |i| matches!(i, MachineInstruction::Return));
            if !last_is_ret {
                // Falling off the end still runs pending defers.
                ctx.run_defers();
                ctx.cleanup_all_local_handles(None);
                ctx.exit_all_tracked_scopes();
                ctx.emit_uncaught_exception_exit();
                let ret_reg = ctx.return_reg();
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
                    src: MachineOperand::Immediate(0),
                });
                ctx.emit(MachineInstruction::Return);
            }
            ctx.strip_unneeded_tracked_scopes();
            ctx.finalize_eh_landing_pads();
        }
        module.add_function(main_func);
    } else if !module.functions.iter().any(|f| f.name == "main") {
        let mut main_func = MachineFunction::new("main");
        main_func.is_exported = true;
        let ret_reg = match target.architecture {
            Architecture::RiscV64 => PhysicalRegister(10), // a0
            _ => PhysicalRegister(0),
        };
        main_func.entry_block_mut().push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(ret_reg)),
            src: MachineOperand::Immediate(0),
        });
        main_func.entry_block_mut().push(MachineInstruction::Return);
        module.add_function(main_func);
    }

    // Filter out locally defined functions from imports
    module
        .imports
        .retain(|imp| !module.functions.iter().any(|f| &f.name == imp));

    // Scope enter/exit imports are only needed when some function kept its bracket.
    let called: HashSet<String> = module
        .functions
        .iter()
        .flat_map(|f| f.blocks.iter())
        .flat_map(|b| b.instructions.iter())
        .filter_map(|inst| match inst {
            MachineInstruction::Call {
                target: MachineOperand::Symbol(name),
                ..
            } => Some(name.clone()),
            _ => None,
        })
        .collect();
    module
        .imports
        .retain(|imp| !imp.starts_with("adesh_rt_scope_") || called.contains(imp));

    into_result(diagnostics, target)?;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::{hir_lower::ast_to_hir, lexer::Lexer, parser::Parser};
    use adesh_object::{Architecture, TargetDescriptor};

    #[test]
    fn test_aarch64_lowering_uses_x29_frame_pointer() {
        let target = TargetDescriptor::from_triple("aarch64-apple-darwin").expect("valid triple");
        assert_eq!(target.architecture, Architecture::AArch64);

        let mut func = MachineFunction::new("test_aarch64_fp");
        let mut module = NativeModule::new("test_mod");
        let ctx = FunctionLoweringContext::new(&mut func, &mut module, &target);

        // Frame pointer on AArch64 must be PhysicalRegister(29) (X29)
        assert_eq!(ctx.frame_pointer_reg(), PhysicalRegister(29));

        // On x86-64, frame pointer must be PhysicalRegister(5) (RBP)
        let x86_target =
            TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").expect("valid triple");
        let mut x86_func = MachineFunction::new("test_x86_fp");
        let mut x86_module = NativeModule::new("test_x86_mod");
        let x86_ctx = FunctionLoweringContext::new(&mut x86_func, &mut x86_module, &x86_target);
        assert_eq!(x86_ctx.frame_pointer_reg(), PhysicalRegister(5));
    }

    #[test]
    fn math_stdlib_calls_use_aot_specs_without_jit_module_bridge() {
        let source = r#"
            import "Math" as Math;
            fn main() {
                print(Math.abs(-99));
            }
        "#;
        let tokens = Lexer::new(source).tokenize().expect("lex Math program");
        let ast = Parser::new(tokens, None)
            .parse_program()
            .expect("parse Math program");
        let hir = ast_to_hir(&ast, true).expect("lower Math program to HIR");
        let target =
            TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid Windows target");
        let module = lower_hir_module(&hir, &target).expect("lower Math program natively");

        let calls: Vec<&str> = module
            .functions
            .iter()
            .flat_map(|function| function.blocks.iter())
            .flat_map(|block| block.instructions.iter())
            .filter_map(|instruction| match instruction {
                MachineInstruction::Call {
                    target: MachineOperand::Symbol(symbol),
                    ..
                } => Some(symbol.as_str()),
                _ => None,
            })
            .collect();

        assert!(
            calls.contains(&"adesh_std_math_abs_i64"),
            "Math.abs should lower to the AOT stdlib call spec; calls: {calls:?}"
        );
        assert!(
            !calls.contains(&"adesh_std_math_module"),
            "Math.abs must not require the compiler-side JIT module bridge; calls: {calls:?}"
        );

        let source = r#"
            import Math;
            fn main() {
                print(Math.sin(10));
            }
        "#;
        let tokens = Lexer::new(source)
            .tokenize()
            .expect("lex bare Math program");
        let ast = Parser::new(tokens, None)
            .parse_program()
            .expect("parse bare Math program");
        let hir = ast_to_hir(&ast, true).expect("lower bare Math program to HIR");
        let module = lower_hir_module(&hir, &target).expect("lower bare Math program natively");
        let calls: Vec<&str> = module
            .functions
            .iter()
            .flat_map(|function| function.blocks.iter())
            .flat_map(|block| block.instructions.iter())
            .filter_map(|instruction| match instruction {
                MachineInstruction::Call {
                    target: MachineOperand::Symbol(symbol),
                    ..
                } => Some(symbol.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            calls.contains(&"adesh_std_math_sin"),
            "bare Math.sin should lower to the AOT stdlib call spec; calls: {calls:?}"
        );
        assert!(
            !calls.contains(&"adesh_std_math_module"),
            "bare Math.sin must not require the compiler-side JIT module bridge; calls: {calls:?}"
        );
    }

    #[test]
    fn aot_rejects_unsupported_math_without_emitting_jit_bridge_symbol() {
        let source = r#"
            import Math;
            fn main() {
                print(Math.atan2(1, 1));
            }
        "#;
        let tokens = Lexer::new(source)
            .tokenize()
            .expect("lex unsupported Math program");
        let ast = Parser::new(tokens, None)
            .parse_program()
            .expect("parse unsupported Math program");
        let hir = ast_to_hir(&ast, true).expect("lower unsupported Math program to HIR");
        let target =
            TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid Windows target");
        let error = lower_hir_module(&hir, &target)
            .expect_err("unsupported Math.atan2 must fail during native lowering");
        let message = error.to_string();
        assert!(message.contains("unknown function `atan2`"), "{message}");
        assert!(!message.contains("adesh_std_math_module"), "{message}");
    }
}
