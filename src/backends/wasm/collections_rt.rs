//! Runtime WASM layout for stdlib Collections instances.
//!
//! Each instance is a heap pointer:
//! `[kind:i32][len:i32][cap:i32][aux:i32]` followed by `cap` items of 32 bytes.
//! Item: `[tag:i32][value-tag:i32][payload:f64][aux:f64]`.
//! Tags: 0 null, 1 number, 2 string pointer, 3 bool.

use super::compiler::{CompilerContext, gen_expr_f64, gen_expr_i32, is_string_expr};
use super::encoder::{write_i32_leb, write_u32_leb};
use crate::parsing::ast::{Expr, ExprKind, Value};

const KIND_VECDEQUE: i32 = 1;
const KIND_HASHSET: i32 = 2;
const KIND_BTREEMAP: i32 = 3;
const KIND_BINARYHEAP: i32 = 4;
const KIND_PRIORITY: i32 = 5;
const KIND_BITSET: i32 = 6;
const KIND_RING: i32 = 7;

const HEADER: i32 = 16;
const STRIDE: i32 = 32;
/// Scratch slot in linear memory, already reserved by the WASM ABI.
const PTR_SLOT: i32 = 24;

fn kind_of_name(name: &str) -> Option<i32> {
    Some(match name {
        "VecDeque" => KIND_VECDEQUE,
        "HashSet" => KIND_HASHSET,
        "BTreeMap" => KIND_BTREEMAP,
        "BinaryHeap" => KIND_BINARYHEAP,
        "PriorityQueue" => KIND_PRIORITY,
        "BitSet" => KIND_BITSET,
        "RingBuffer" => KIND_RING,
        _ => return None,
    })
}

fn class_name(kind: i32) -> &'static str {
    match kind {
        KIND_VECDEQUE => "VecDeque",
        KIND_HASHSET => "HashSet",
        KIND_BTREEMAP => "BTreeMap",
        KIND_BINARYHEAP => "BinaryHeap",
        KIND_PRIORITY => "PriorityQueue",
        KIND_BITSET => "BitSet",
        KIND_RING => "RingBuffer",
        _ => "VecDeque",
    }
}

pub(super) fn collection_kind(name: &str, ctx: &CompilerContext) -> Option<i32> {
    if let Some(ty) = ctx.locals_types.get(name) {
        if let Some(rest) = ty.strip_prefix("coll:") {
            return kind_of_name(rest.split(':').next().unwrap_or(rest));
        }
    }
    match ctx.var_values.get(name) {
        Some(Value::Object(map)) => match map.get("__class") {
            Some(Value::Str(class)) => kind_of_name(class),
            _ => None,
        },
        _ => None,
    }
}

struct Loc {
    ptr: u32,
    tag: u32,
    needle: u32,
    idx: u32,
    payload: u32,
    aux: u32,
}

fn locs(ctx: &CompilerContext) -> Result<Loc, String> {
    Ok(Loc {
        ptr: *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?,
        tag: *ctx
            .locals_i32
            .get("__scratch_val")
            .ok_or("no __scratch_val")?,
        needle: *ctx
            .locals_i32
            .get("__scratch_ptr")
            .ok_or("no __scratch_ptr")?,
        idx: *ctx
            .locals_i32
            .get("__adesh_for_idx")
            .ok_or("no __adesh_for_idx")?,
        payload: *ctx
            .locals_f64
            .get("__scratch_f64")
            .ok_or("no __scratch_f64")?,
        aux: *ctx
            .locals_f64
            .get("__scratch_f64_2")
            .ok_or("no __scratch_f64_2")?,
    })
}

fn i32c(out: &mut Vec<u8>, v: i32) {
    out.push(0x41);
    write_i32_leb(v, out);
}
fn get(out: &mut Vec<u8>, idx: u32) {
    out.push(0x20);
    write_u32_leb(idx, out);
}
fn set(out: &mut Vec<u8>, idx: u32) {
    out.push(0x21);
    write_u32_leb(idx, out);
}
fn tee(out: &mut Vec<u8>, idx: u32) {
    out.push(0x22);
    write_u32_leb(idx, out);
}
fn load_i32(out: &mut Vec<u8>, off: i32) {
    out.push(0x28);
    out.push(0x02);
    write_u32_leb(off as u32, out);
}
fn store_i32(out: &mut Vec<u8>, off: i32) {
    out.push(0x36);
    out.push(0x02);
    write_u32_leb(off as u32, out);
}
fn load_f64(out: &mut Vec<u8>, off: i32) {
    out.push(0x2B);
    out.push(0x03);
    write_u32_leb(off as u32, out);
}
fn store_f64(out: &mut Vec<u8>, off: i32) {
    out.push(0x39);
    out.push(0x03);
    write_u32_leb(off as u32, out);
}
fn trunc(out: &mut Vec<u8>) {
    out.push(0xFC);
    out.push(0x02);
}

fn item_base(out: &mut Vec<u8>, ptr: u32, idx: u32) {
    get(out, ptr);
    get(out, idx);
    i32c(out, STRIDE);
    out.push(0x6C);
    out.push(0x6A);
}

fn emit_new(kind: i32, cap: i32, out: &mut Vec<u8>, ctx: &CompilerContext) -> Result<(), String> {
    let loc = locs(ctx)?;
    let cap = cap.max(1);
    i32c(out, HEADER + cap * STRIDE);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    tee(out, loc.ptr);
    i32c(out, kind);
    store_i32(out, 0);
    get(out, loc.ptr);
    i32c(out, 0);
    store_i32(out, 4);
    get(out, loc.ptr);
    i32c(out, cap);
    store_i32(out, 8);
    get(out, loc.ptr);
    i32c(out, 0);
    store_i32(out, 12);
    get(out, loc.ptr);
    Ok(())
}

fn emit_recv(target: &Expr, out: &mut Vec<u8>, ctx: &mut CompilerContext) -> Result<u32, String> {
    let loc = locs(ctx)?;
    gen_expr_i32(target, out, ctx)?;
    set(out, loc.ptr);
    Ok(loc.ptr)
}

fn writeback(
    target: &Expr,
    ptr: u32,
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
) -> Result<(), String> {
    let ExprKind::Variable(name) = &target.kind else {
        return Err("WASM collection mutation needs a variable receiver".into());
    };
    if let Some(&idx) = ctx.locals_f64.get(name) {
        get(out, ptr);
        out.push(0xB7);
        set(out, idx);
    } else if let Some(&idx) = ctx.locals_i32.get(name) {
        get(out, ptr);
        set(out, idx);
    } else if let Some(&off) = ctx.global_vars.get(name) {
        i32c(out, off as i32);
        get(out, ptr);
        out.push(0xB7);
        store_f64(out, 0);
    } else {
        return Err(format!("WASM collection `{name}` has no slot"));
    }
    Ok(())
}

fn emit_item_from_expr(
    arg: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let loc = locs(ctx)?;
    if is_string_expr(arg, ctx) {
        i32c(out, 2);
        set(out, loc.tag);
        gen_expr_i32(arg, out, ctx)?;
        out.push(0xB7);
        set(out, loc.payload);
    } else {
        i32c(out, 1);
        set(out, loc.tag);
        gen_expr_f64(arg, out, ctx)?;
        set(out, loc.payload);
    }
    Ok(())
}

fn store_item(out: &mut Vec<u8>, loc: &Loc, value_tag: Option<u32>) {
    item_base(out, loc.ptr, loc.idx);
    get(out, loc.tag);
    store_i32(out, HEADER);
    item_base(out, loc.ptr, loc.idx);
    get(out, loc.payload);
    store_f64(out, HEADER + 8);
    if let Some(vtag) = value_tag {
        item_base(out, loc.ptr, loc.idx);
        get(out, vtag);
        store_i32(out, HEADER + 4);
        item_base(out, loc.ptr, loc.idx);
        get(out, loc.aux);
        store_f64(out, HEADER + 16);
    }
}

fn grow(out: &mut Vec<u8>, ctx: &CompilerContext) -> Result<(), String> {
    let loc = locs(ctx)?;
    get(out, loc.ptr);
    load_i32(out, 4);
    get(out, loc.ptr);
    load_i32(out, 8);
    out.push(0x49); // i32.lt_u len < cap
    out.push(0x04);
    out.push(0x40);
    out.push(0x05);
    get(out, loc.ptr);
    load_i32(out, 8);
    i32c(out, 2);
    out.push(0x6C);
    tee(out, loc.needle); // new cap; needle reused, restored by caller afterwards if needed
    i32c(out, STRIDE);
    out.push(0x6C);
    i32c(out, HEADER);
    out.push(0x6A);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    tee(out, loc.tag); // new ptr in tag temporarily — tag overwritten later by caller
    // The caller reloads tag from the pushed item after grow. Safe if grow finishes first.
    get(out, loc.tag);
    get(out, loc.ptr);
    load_i32(out, 0);
    store_i32(out, 0);
    get(out, loc.tag);
    get(out, loc.ptr);
    load_i32(out, 4);
    store_i32(out, 4);
    get(out, loc.tag);
    get(out, loc.needle);
    store_i32(out, 8);
    get(out, loc.tag);
    get(out, loc.ptr);
    load_i32(out, 12);
    store_i32(out, 12);
    i32c(out, 0);
    set(out, loc.idx);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    get(out, loc.idx);
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    for slot in 0..4 {
        get(out, loc.tag);
        get(out, loc.idx);
        i32c(out, STRIDE);
        out.push(0x6C);
        out.push(0x6A);
        get(out, loc.ptr);
        get(out, loc.idx);
        i32c(out, STRIDE);
        out.push(0x6C);
        out.push(0x6A);
        load_f64(out, HEADER + slot * 8);
        set(out, loc.aux);
        get(out, loc.aux);
        store_f64(out, HEADER + slot * 8);
    }
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6A);
    set(out, loc.idx);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    get(out, loc.tag);
    set(out, loc.ptr);
    out.push(0x0B);
    Ok(())
}

fn copy_item(out: &mut Vec<u8>, loc: &Loc, dst: u32, src: u32) {
    for slot in 0..4 {
        get(out, loc.ptr);
        get(out, dst);
        i32c(out, STRIDE);
        out.push(0x6C);
        out.push(0x6A);
        get(out, loc.ptr);
        get(out, src);
        i32c(out, STRIDE);
        out.push(0x6C);
        out.push(0x6A);
        load_f64(out, HEADER + slot * 8);
        // loc.payload is free during a copy; loc.aux may hold a pop result.
        set(out, loc.payload);
        get(out, loc.payload);
        store_f64(out, HEADER + slot * 8);
    }
}

fn shift_left(out: &mut Vec<u8>, loc: &Loc) {
    i32c(out, 0);
    set(out, loc.idx);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6A);
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    // dst = idx, src = idx+1. idx local is dst; compute src in needle.
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6A);
    set(out, loc.needle);
    copy_item(out, loc, loc.idx, loc.needle);
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6A);
    set(out, loc.idx);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
}

fn shift_right(out: &mut Vec<u8>, loc: &Loc) {
    get(out, loc.ptr);
    load_i32(out, 4);
    set(out, loc.idx);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    get(out, loc.idx);
    out.push(0x45);
    out.push(0x0D);
    write_u32_leb(1, out);
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6B);
    set(out, loc.needle);
    copy_item(out, loc, loc.idx, loc.needle);
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6B);
    set(out, loc.idx);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
}

fn set_len_delta(out: &mut Vec<u8>, ptr: u32, delta: i32) {
    get(out, ptr);
    get(out, ptr);
    load_i32(out, 4);
    i32c(out, delta);
    out.push(0x6A);
    store_i32(out, 4);
}

fn push_back(
    target: &Expr,
    arg: &Expr,
    aux_expr: Option<&Expr>,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_recv(target, out, ctx)?;
    grow(out, ctx)?;
    writeback(target, loc.ptr, out, ctx)?;
    emit_item_from_expr(arg, out, ctx)?;
    let mut value_tag = None;
    if let Some(aux_expr) = aux_expr {
        // Save the key, evaluate the value, then restore the key.
        i32c(out, PTR_SLOT);
        get(out, loc.tag);
        store_i32(out, 0);
        i32c(out, 28);
        get(out, loc.payload);
        store_f64(out, 0);
        emit_item_from_expr(aux_expr, out, ctx)?;
        get(out, loc.payload);
        set(out, loc.aux);
        get(out, loc.tag);
        set(out, loc.needle);
        i32c(out, PTR_SLOT);
        load_i32(out, 0);
        set(out, loc.tag);
        i32c(out, 28);
        load_f64(out, 0);
        set(out, loc.payload);
        value_tag = Some(loc.needle);
    }
    get(out, loc.ptr);
    load_i32(out, 4);
    set(out, loc.idx);
    store_item(out, &loc, value_tag);
    set_len_delta(out, loc.ptr, 1);
    Ok(())
}

fn pop_end(
    target: &Expr,
    front: bool,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_recv(target, out, ctx)?;
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x45);
    out.push(0x04);
    out.push(0x7C);
    out.push(0x44);
    out.extend(&f64::NAN.to_bits().to_le_bytes());
    out.push(0x05);
    if front {
        i32c(out, 0);
    } else {
        get(out, loc.ptr);
        load_i32(out, 4);
        i32c(out, 1);
        out.push(0x6B);
    }
    set(out, loc.idx);
    item_base(out, loc.ptr, loc.idx);
    load_f64(out, HEADER + 8);
    if front {
        shift_left(out, &loc);
    }
    set_len_delta(out, loc.ptr, -1);
    out.push(0x0B);
    Ok(())
}

/// Compare C strings whose pointers sit in `a_local` and memory slot PTR_SLOT.
/// Leaves i32. Uses idx as the walk counter, so the caller must save idx.
fn cstr_eq(a_local: u32, walk: u32, out: &mut Vec<u8>) {
    i32c(out, 0);
    set(out, walk);
    out.push(0x02);
    out.push(0x7F);
    out.push(0x03);
    out.push(0x40);
    get(out, a_local);
    get(out, walk);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    i32c(out, PTR_SLOT);
    load_i32(out, 0);
    get(out, walk);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x47);
    out.push(0x04);
    out.push(0x40);
    i32c(out, 0);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    get(out, a_local);
    get(out, walk);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x45);
    out.push(0x04);
    out.push(0x40);
    i32c(out, 1);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    get(out, walk);
    i32c(out, 1);
    out.push(0x6A);
    set(out, walk);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
}

fn find_item(arg: &Expr, out: &mut Vec<u8>, ctx: &mut CompilerContext) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_item_from_expr(arg, out, ctx)?;
    get(out, loc.payload);
    trunc(out);
    set(out, loc.needle);
    // loop index lives in a memory slot so byte walks can use loc.idx
    i32c(out, 28);
    i32c(out, 0);
    store_i32(out, 0);
    out.push(0x02);
    out.push(0x7F);
    out.push(0x03);
    out.push(0x40);
    i32c(out, 28);
    load_i32(out, 0);
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x4F);
    out.push(0x04);
    out.push(0x40);
    i32c(out, 0);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    // item index -> loc.tag temporarily? tag holds arg tag. Use aux path.
    i32c(out, 28);
    load_i32(out, 0);
    set(out, loc.tag); // overwrites arg tag; string vs number decided from arg again below
    get(out, loc.tag);
    set(out, loc.idx);
    if true {
        // Decide by needle: if arg was string, compare bytes; else compare payload.
        // Arg tag was overwritten. Recompute from the expression class.
    }
    let string_key = is_string_expr(arg, ctx);
    if string_key {
        i32c(out, PTR_SLOT);
        item_base(out, loc.ptr, loc.idx);
        load_f64(out, HEADER + 8);
        trunc(out);
        store_i32(out, 0);
        cstr_eq(loc.needle, loc.idx, out);
    } else {
        item_base(out, loc.ptr, loc.idx);
        load_f64(out, HEADER + 8);
        get(out, loc.payload);
        out.push(0x61);
    }
    out.push(0x04);
    out.push(0x40);
    i32c(out, 1);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    i32c(out, 28);
    i32c(out, 28);
    load_i32(out, 0);
    i32c(out, 1);
    out.push(0x6A);
    store_i32(out, 0);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    Ok(())
}

fn mark_elem(recv: &str, arg: &Expr, ctx: &mut CompilerContext) {
    let kind = collection_kind(recv, ctx).unwrap_or(KIND_VECDEQUE);
    let elem = if is_string_expr(arg, ctx) {
        "str"
    } else {
        "num"
    };
    ctx.locals_types.insert(
        recv.to_string(),
        format!("coll:{}:{elem}", class_name(kind)),
    );
}

fn elem_ty(recv: &str, ctx: &CompilerContext) -> Option<String> {
    if ctx
        .locals_types
        .get(recv)
        .is_some_and(|t| t.ends_with(":str"))
    {
        Some("string".into())
    } else if let Some(Value::Object(map)) = ctx.var_values.get(recv) {
        if let Some(Value::Array(items)) = map.get("__items") {
            if items.iter().any(|v| matches!(v, Value::Str(_))) {
                return Some("string".into());
            }
        }
        if map.values().any(|v| matches!(v, Value::Str(_))) {
            return Some("string".into());
        }
        Some("number".into())
    } else {
        Some("number".into())
    }
}

pub(super) fn emit_collection_f64(
    callee: &Expr,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<Option<Option<String>>, String> {
    let ExprKind::Get(target, method) = &callee.kind else {
        return Ok(None);
    };
    if let ExprKind::Variable(module) = &target.kind {
        if super::compile_eval::is_collections_module_name(module) {
            let Some(kind) = kind_of_name(method) else {
                return Ok(None);
            };
            let cap = if kind == KIND_RING {
                match args.first().map(|a| &a.kind) {
                    Some(ExprKind::Literal(Value::Number(n))) => *n as i32,
                    _ => 4,
                }
            } else {
                4
            };
            emit_new(kind, cap, out, ctx)?;
            out.push(0xB7);
            return Ok(Some(Some(format!("coll:{method}"))));
        }
    }
    let ExprKind::Variable(recv) = &target.kind else {
        return Ok(None);
    };
    let Some(kind) = collection_kind(recv, ctx) else {
        return Ok(None);
    };
    let loc = locs(ctx)?;
    match (kind, method.as_str()) {
        (_, "len" | "length") => {
            emit_recv(target, out, ctx)?;
            get(out, loc.ptr);
            load_i32(out, 4);
            out.push(0xB7);
            Ok(Some(Some("number".into())))
        }
        (KIND_VECDEQUE, "pushBack") | (KIND_BINARYHEAP, "push") | (KIND_BITSET, "set") => {
            let arg = args.first().ok_or("collection method needs an argument")?;
            if kind == KIND_BITSET || kind == KIND_HASHSET {
                emit_recv(target, out, ctx)?;
                find_item(arg, out, ctx)?;
                out.push(0x45);
                out.push(0x04);
                out.push(0x40);
                push_back(target, arg, None, out, ctx)?;
                out.push(0x0B);
            } else {
                push_back(target, arg, None, out, ctx)?;
            }
            mark_elem(recv, arg, ctx);
            zero_f64(out);
            Ok(Some(None))
        }
        (KIND_HASHSET, "insert") => {
            let arg = args.first().ok_or("insert needs a value")?;
            emit_recv(target, out, ctx)?;
            find_item(arg, out, ctx)?;
            out.push(0x45);
            out.push(0x04);
            out.push(0x40);
            push_back(target, arg, None, out, ctx)?;
            out.push(0x0B);
            mark_elem(recv, arg, ctx);
            zero_f64(out);
            Ok(Some(None))
        }
        (KIND_RING, "push") => {
            let arg = args.first().ok_or("push needs a value")?;
            emit_recv(target, out, ctx)?;
            get(out, loc.ptr);
            load_i32(out, 4);
            get(out, loc.ptr);
            load_i32(out, 8);
            out.push(0x4F);
            out.push(0x04);
            out.push(0x40);
            shift_left(out, &loc);
            set_len_delta(out, loc.ptr, -1);
            out.push(0x0B);
            push_back(target, arg, None, out, ctx)?;
            mark_elem(recv, arg, ctx);
            zero_f64(out);
            Ok(Some(None))
        }
        (KIND_PRIORITY, "push") => {
            let arg = args.first().ok_or("push needs a value")?;
            let prio = args.get(1).ok_or("push needs a priority")?;
            push_back(target, arg, Some(prio), out, ctx)?;
            mark_elem(recv, arg, ctx);
            zero_f64(out);
            Ok(Some(None))
        }
        (KIND_VECDEQUE, "pushFront") => {
            let arg = args.first().ok_or("pushFront needs a value")?;
            emit_recv(target, out, ctx)?;
            grow(out, ctx)?;
            writeback(target, loc.ptr, out, ctx)?;
            shift_right(out, &loc);
            emit_item_from_expr(arg, out, ctx)?;
            i32c(out, 0);
            set(out, loc.idx);
            store_item(out, &loc, None);
            set_len_delta(out, loc.ptr, 1);
            mark_elem(recv, arg, ctx);
            zero_f64(out);
            Ok(Some(None))
        }
        (KIND_VECDEQUE, "popFront") | (KIND_RING, "pop") => {
            pop_end(target, true, out, ctx)?;
            Ok(Some(elem_ty(recv, ctx)))
        }
        (KIND_VECDEQUE, "popBack") => {
            pop_end(target, false, out, ctx)?;
            Ok(Some(elem_ty(recv, ctx)))
        }
        (KIND_BINARYHEAP, "pop") => {
            pop_best(target, false, out, ctx)?;
            Ok(Some(Some("number".into())))
        }
        (KIND_PRIORITY, "pop") => {
            pop_best(target, true, out, ctx)?;
            Ok(Some(elem_ty(recv, ctx)))
        }
        (KIND_HASHSET, "contains") | (KIND_BITSET, "test") => {
            let arg = args.first().ok_or("contains needs a value")?;
            emit_recv(target, out, ctx)?;
            find_item(arg, out, ctx)?;
            out.push(0xB7);
            Ok(Some(Some("bool".into())))
        }
        (KIND_BTREEMAP, "insert") => {
            let key = args.first().ok_or("insert needs a key")?;
            let val = args.get(1).ok_or("insert needs a value")?;
            map_insert(target, key, val, out, ctx)?;
            mark_elem(recv, val, ctx);
            zero_f64(out);
            Ok(Some(None))
        }
        (KIND_BTREEMAP, "get") => {
            let key = args.first().ok_or("get needs a key")?;
            map_get(target, key, out, ctx)?;
            Ok(Some(elem_ty(recv, ctx)))
        }
        _ => Ok(None),
    }
}

fn zero_f64(out: &mut Vec<u8>) {
    out.push(0x44);
    out.extend(&0.0f64.to_bits().to_le_bytes());
}

fn pop_best(
    target: &Expr,
    priority: bool,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_recv(target, out, ctx)?;
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x45);
    out.push(0x04);
    out.push(0x7C);
    out.push(0x44);
    out.extend(&f64::NAN.to_bits().to_le_bytes());
    out.push(0x05);
    i32c(out, 0);
    set(out, loc.needle); // best index
    i32c(out, 0);
    set(out, loc.idx);
    let field = if priority { HEADER + 16 } else { HEADER + 8 };
    item_base_fixed(out, loc.ptr, 0);
    load_f64(out, field);
    set(out, loc.payload);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    get(out, loc.idx);
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    item_base(out, loc.ptr, loc.idx);
    load_f64(out, field);
    get(out, loc.payload);
    out.push(0x64);
    out.push(0x04);
    out.push(0x40);
    get(out, loc.idx);
    set(out, loc.needle);
    item_base(out, loc.ptr, loc.idx);
    load_f64(out, field);
    set(out, loc.payload);
    out.push(0x0B);
    get(out, loc.idx);
    i32c(out, 1);
    out.push(0x6A);
    set(out, loc.idx);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    // result payload of best
    get(out, loc.needle);
    set(out, loc.idx);
    item_base(out, loc.ptr, loc.idx);
    load_f64(out, HEADER + 8);
    set(out, loc.aux);
    // last index
    get(out, loc.ptr);
    load_i32(out, 4);
    i32c(out, 1);
    out.push(0x6B);
    set(out, loc.tag);
    copy_item(out, &loc, loc.needle, loc.tag);
    get(out, loc.ptr);
    get(out, loc.tag);
    store_i32(out, 4);
    get(out, loc.aux);
    out.push(0x0B);
    Ok(())
}

fn item_base_fixed(out: &mut Vec<u8>, ptr: u32, index: i32) {
    get(out, ptr);
    i32c(out, index * STRIDE);
    out.push(0x6A);
}

fn map_insert(
    target: &Expr,
    key: &Expr,
    val: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_recv(target, out, ctx)?;
    // search key
    find_item_index(key, out, ctx)?;
    // find leaves index or -1 in... we'll use a dedicated search that leaves i32 index
    out.push(0x22);
    write_u32_leb(loc.idx, out);
    i32c(out, 0);
    out.push(0x4E); // idx >= 0
    out.push(0x04);
    out.push(0x40);
    emit_item_from_expr(val, out, ctx)?;
    item_base(out, loc.ptr, loc.idx);
    get(out, loc.tag);
    store_i32(out, HEADER + 4);
    item_base(out, loc.ptr, loc.idx);
    get(out, loc.payload);
    store_f64(out, HEADER + 16);
    out.push(0x05);
    push_back(target, key, Some(val), out, ctx)?;
    out.push(0x0B);
    Ok(())
}

fn map_get(
    target: &Expr,
    key: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_recv(target, out, ctx)?;
    find_item_index(key, out, ctx)?;
    tee(out, loc.idx);
    i32c(out, 0);
    out.push(0x4E);
    out.push(0x04);
    out.push(0x7C);
    item_base(out, loc.ptr, loc.idx);
    load_f64(out, HEADER + 16);
    out.push(0x05);
    out.push(0x44);
    out.extend(&f64::NAN.to_bits().to_le_bytes());
    out.push(0x0B);
    Ok(())
}

/// Leaves i32 index of `key`, or -1.
fn find_item_index(arg: &Expr, out: &mut Vec<u8>, ctx: &mut CompilerContext) -> Result<(), String> {
    let loc = locs(ctx)?;
    emit_item_from_expr(arg, out, ctx)?;
    get(out, loc.payload);
    trunc(out);
    set(out, loc.needle);
    i32c(out, 28);
    i32c(out, 0);
    store_i32(out, 0);
    out.push(0x02);
    out.push(0x7F);
    out.push(0x03);
    out.push(0x40);
    i32c(out, 28);
    load_i32(out, 0);
    get(out, loc.ptr);
    load_i32(out, 4);
    out.push(0x4F);
    out.push(0x04);
    out.push(0x40);
    i32c(out, -1);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    i32c(out, 28);
    load_i32(out, 0);
    set(out, loc.idx);
    if is_string_expr(arg, ctx) {
        i32c(out, PTR_SLOT);
        item_base(out, loc.ptr, loc.idx);
        load_f64(out, HEADER + 8);
        trunc(out);
        store_i32(out, 0);
        cstr_eq(loc.needle, loc.idx, out);
    } else {
        item_base(out, loc.ptr, loc.idx);
        load_f64(out, HEADER + 8);
        get(out, loc.payload);
        out.push(0x61);
    }
    out.push(0x04);
    out.push(0x40);
    i32c(out, 28);
    load_i32(out, 0);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    i32c(out, 28);
    i32c(out, 28);
    load_i32(out, 0);
    i32c(out, 1);
    out.push(0x6A);
    store_i32(out, 0);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    Ok(())
}
