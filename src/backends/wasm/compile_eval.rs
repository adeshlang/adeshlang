//! Compile-time evaluation of WASM method calls and collection constructors.
//! Results feed the flow-sensitive `var_values` snapshots used by codegen.

use crate::parsing::ast::{Expr, ExprKind, StmtKind, Value};
use crate::utils::collections::{FastMap, ObjectMap};
use std::sync::Arc;

use super::compiler::expr_to_value_env;

fn object(fields: ObjectMap<Value>) -> Value {
    Value::Object(Arc::new(fields))
}

fn class_of(val: &Value) -> Option<String> {
    let Value::Object(map) = val else {
        return None;
    };
    match map.get("__class") {
        Some(Value::Str(name)) => Some(name.clone()),
        _ => None,
    }
}

fn items_of(val: &Value) -> Vec<Value> {
    let Value::Object(map) = val else {
        return Vec::new();
    };
    match map.get("__items") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

fn with_items(val: &Value, items: Vec<Value>) -> Value {
    let Value::Object(map) = val else {
        return val.clone();
    };
    let mut next = (**map).clone();
    next.insert("__items".into(), Value::Array(items));
    object(next)
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        _ => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => {
                crate::execution::runtime_core::format::fmt(a)
                    == crate::execution::runtime_core::format::fmt(b)
            }
        },
    }
}

fn key_string(val: &Value) -> String {
    match val {
        Value::Str(s) => s.clone(),
        other => crate::execution::runtime_core::format::fmt(other),
    }
}

fn cmp_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
        _ => match (a, b) {
            (Value::Str(x), Value::Str(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        },
    }
}

pub(super) fn collections_module() -> Value {
    let mut fields = ObjectMap::default();
    fields.insert("__class".into(), Value::Str("CollectionsModule".into()));
    object(fields)
}

pub(super) fn is_collections_module_name(name: &str) -> bool {
    matches!(
        name,
        "Collections" | "std:Collections" | "collections" | "std:collections"
    )
}

pub(super) fn construct_collection(kind: &str, args: &[Value]) -> Option<Value> {
    let mut fields = ObjectMap::default();
    fields.insert("__class".into(), Value::Str(kind.into()));
    match kind {
        "VecDeque" | "HashSet" | "BinaryHeap" | "PriorityQueue" | "BitSet" => {
            fields.insert("__items".into(), Value::Array(Vec::new()));
        }
        "BTreeMap" => {}
        "RingBuffer" => {
            let cap = args.first().and_then(Value::as_f64).unwrap_or(4.0) as usize;
            fields.insert("__items".into(), Value::Array(Vec::new()));
            fields.insert("__cap".into(), Value::Number(cap as f64));
        }
        _ => return None,
    }
    Some(object(fields))
}

fn fmt_join_elem(val: &Value) -> String {
    match val {
        Value::Str(s) => s.clone(),
        other => crate::execution::runtime_core::format::fmt(other),
    }
}

fn eval_lambda(callback: &Expr, item: &Value, env: &FastMap<String, Value>) -> Option<Value> {
    let ExprKind::Fn(params, body, _) = &callback.kind else {
        return None;
    };
    let mut local = env.clone();
    if let Some(param) = params.first() {
        local.insert(param.0.clone(), item.clone());
    }
    for stmt in body.iter() {
        if let StmtKind::Return(Some(ret)) = &stmt.kind {
            return expr_to_value_env(ret, &local);
        }
        if let StmtKind::ExprStmt(e) = &stmt.kind {
            return expr_to_value_env(e, &local);
        }
    }
    Some(item.clone())
}

/// Evaluate a method that does not need to write the receiver back.
pub(super) fn eval_method(
    receiver: &Value,
    method: &str,
    args: &[Value],
    arg_exprs: &[Expr],
    env: &FastMap<String, Value>,
) -> Option<(Value, Value)> {
    if let Some(class) = class_of(receiver) {
        if class == "CollectionsModule" {
            return construct_collection(method, args).map(|inst| (receiver.clone(), inst));
        }
        return eval_collection_method(receiver, &class, method, args);
    }
    match receiver {
        Value::Array(arr) => eval_array_method(arr, method, args, arg_exprs, env, false),
        Value::Tuple(arr) => eval_array_method(arr, method, args, arg_exprs, env, true),
        Value::Str(s) => eval_string_method(s, method, args),
        Value::Object(map) => eval_object_method(map.as_ref(), method, args),
        _ => None,
    }
}

fn eval_array_method(
    arr: &[Value],
    method: &str,
    args: &[Value],
    arg_exprs: &[Expr],
    env: &FastMap<String, Value>,
    tuple: bool,
) -> Option<(Value, Value)> {
    let mut items = arr.to_vec();
    let mut mutated = false;
    let result = match method {
        "push" => {
            items.push(args.first()?.clone());
            mutated = true;
            Value::Null
        }
        "pop" => {
            mutated = true;
            items.pop().unwrap_or(Value::Null)
        }
        "len" | "length" => Value::Number(items.len() as f64),
        "indexOf" => {
            let needle = args.first()?;
            let idx = items
                .iter()
                .position(|v| values_equal(v, needle))
                .map(|i| i as f64)
                .unwrap_or(-1.0);
            Value::Number(idx)
        }
        "includes" | "contains" => {
            let needle = args.first()?;
            Value::Bool(items.iter().any(|v| values_equal(v, needle)))
        }
        "concat" => {
            if let Some(Value::Array(other) | Value::Tuple(other)) = args.first() {
                items.extend(other.clone());
            } else if let Some(v) = args.first() {
                items.push(v.clone());
            }
            Value::Array(items.clone())
        }
        "slice" => {
            let start = args.first().and_then(Value::as_f64).unwrap_or(0.0) as isize;
            let end = args
                .get(1)
                .and_then(Value::as_f64)
                .map(|n| n as isize)
                .unwrap_or(items.len() as isize);
            let len = items.len() as isize;
            let start = if start < 0 {
                (len + start).max(0)
            } else {
                start.min(len)
            } as usize;
            let end = if end < 0 {
                (len + end).max(0)
            } else {
                end.min(len)
            } as usize;
            Value::Array(items.get(start..end.max(start)).unwrap_or(&[]).to_vec())
        }
        "join" => {
            let sep = args
                .first()
                .map(fmt_join_elem)
                .unwrap_or_else(|| ",".to_string());
            Value::Str(
                items
                    .iter()
                    .map(fmt_join_elem)
                    .collect::<Vec<_>>()
                    .join(&sep),
            )
        }
        "flat" => {
            let mut flat = Vec::new();
            for item in &items {
                match item {
                    Value::Array(inner) | Value::Tuple(inner) => flat.extend(inner.clone()),
                    other => flat.push(other.clone()),
                }
            }
            Value::Array(flat)
        }
        "map" => {
            let cb = arg_exprs.first()?;
            let mut mapped = Vec::new();
            for item in arr {
                mapped.push(eval_lambda(cb, item, env)?);
            }
            Value::Array(mapped)
        }
        _ => return None,
    };
    let kept = if mutated { items } else { arr.to_vec() };
    // `len` does not change the receiver. Writing an array back made a later
    // `typeof(pair)` report an array for a tuple.
    let receiver = if tuple {
        Value::Tuple(kept)
    } else {
        Value::Array(kept)
    };
    Some((receiver, result))
}

fn eval_string_method(s: &str, method: &str, args: &[Value]) -> Option<(Value, Value)> {
    let result = match method {
        "len" | "length" => Value::Number(s.len() as f64),
        "toUpperCase" => Value::Str(s.to_uppercase()),
        "toLowerCase" => Value::Str(s.to_lowercase()),
        "includes" | "contains" => {
            let needle = args.first().map(fmt_join_elem)?;
            Value::Bool(s.contains(&needle))
        }
        "startsWith" => {
            let needle = args.first().map(fmt_join_elem)?;
            Value::Bool(s.starts_with(&needle))
        }
        "endsWith" => {
            let needle = args.first().map(fmt_join_elem)?;
            Value::Bool(s.ends_with(&needle))
        }
        "trim" => Value::Str(s.trim().to_string()),
        "charAt" => {
            let index = args.first().and_then(Value::as_f64).unwrap_or(0.0) as i64;
            let text = usize::try_from(index)
                .ok()
                .and_then(|at| s.chars().nth(at))
                .map(|ch| ch.to_string())
                .unwrap_or_default();
            Value::Str(text)
        }
        "indexOf" => {
            let needle = args.first().map(fmt_join_elem)?;
            Value::Number(s.find(&needle).map(|at| at as f64).unwrap_or(-1.0))
        }
        "slice" => {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as i64;
            let clamp = |raw: i64| {
                let at = if raw < 0 { len + raw } else { raw };
                at.clamp(0, len) as usize
            };
            let start = clamp(args.first().and_then(Value::as_f64).unwrap_or(0.0) as i64);
            let end = args
                .get(1)
                .and_then(Value::as_f64)
                .map(|n| clamp(n as i64))
                .unwrap_or(chars.len());
            let text: String = if end > start {
                chars[start..end].iter().collect()
            } else {
                String::new()
            };
            Value::Str(text)
        }
        _ => return None,
    };
    Some((Value::Str(s.to_string()), result))
}

fn eval_object_method(
    map: &ObjectMap<Value>,
    method: &str,
    _args: &[Value],
) -> Option<(Value, Value)> {
    match method {
        "len" | "length" => {
            let n = map.keys().filter(|k| !k.starts_with("__")).count();
            Some((
                Value::Object(Arc::new(map.clone())),
                Value::Number(n as f64),
            ))
        }
        "hasKey" | "containsKey" => None,
        _ => None,
    }
}

fn eval_collection_method(
    receiver: &Value,
    class: &str,
    method: &str,
    args: &[Value],
) -> Option<(Value, Value)> {
    let mut items = items_of(receiver);
    let mut mutated = false;
    let result = match (class, method) {
        ("VecDeque", "pushBack") => {
            items.push(args.first()?.clone());
            mutated = true;
            Value::Null
        }
        ("VecDeque", "pushFront") => {
            items.insert(0, args.first()?.clone());
            mutated = true;
            Value::Null
        }
        ("VecDeque", "popFront") => {
            mutated = true;
            if items.is_empty() {
                Value::Null
            } else {
                items.remove(0)
            }
        }
        ("VecDeque", "popBack") => {
            mutated = true;
            items.pop().unwrap_or(Value::Null)
        }
        ("VecDeque", "len" | "length") => Value::Number(items.len() as f64),
        ("HashSet", "insert") => {
            let item = args.first()?.clone();
            if !items.iter().any(|v| values_equal(v, &item)) {
                items.push(item);
            }
            mutated = true;
            Value::Null
        }
        ("HashSet", "contains") => {
            let item = args.first()?;
            Value::Bool(items.iter().any(|v| values_equal(v, item)))
        }
        ("HashSet", "len" | "length") => Value::Number(items.len() as f64),
        ("BTreeMap", "insert") => {
            let key = key_string(args.first()?);
            let val = args.get(1)?.clone();
            let Value::Object(map) = receiver else {
                return None;
            };
            let mut next = (**map).clone();
            next.insert(key, val);
            return Some((object(next), Value::Null));
        }
        ("BTreeMap", "get") => {
            let key = key_string(args.first()?);
            let Value::Object(map) = receiver else {
                return None;
            };
            map.get(&key).cloned().unwrap_or(Value::Null)
        }
        ("BTreeMap", "len" | "length") => {
            let Value::Object(map) = receiver else {
                return None;
            };
            Value::Number(map.keys().filter(|k| !k.starts_with("__")).count() as f64)
        }
        ("BinaryHeap", "push") => {
            items.push(args.first()?.clone());
            mutated = true;
            Value::Null
        }
        ("BinaryHeap", "pop") => {
            mutated = true;
            if items.is_empty() {
                Value::Null
            } else {
                let mut best = 0;
                for i in 1..items.len() {
                    if cmp_values(&items[i], &items[best]) == std::cmp::Ordering::Greater {
                        best = i;
                    }
                }
                items.remove(best)
            }
        }
        ("PriorityQueue", "push") => {
            let val = args.first()?.clone();
            let prio = args.get(1).cloned().unwrap_or(Value::Number(0.0));
            items.push(Value::Tuple(vec![val, prio]));
            mutated = true;
            Value::Null
        }
        ("PriorityQueue", "pop") => {
            mutated = true;
            if items.is_empty() {
                Value::Null
            } else {
                let mut best = 0;
                let prio = |v: &Value| match v {
                    Value::Tuple(t) => t.get(1).cloned().unwrap_or(Value::Number(0.0)),
                    other => other.clone(),
                };
                for i in 1..items.len() {
                    if cmp_values(&prio(&items[i]), &prio(&items[best]))
                        == std::cmp::Ordering::Greater
                    {
                        best = i;
                    }
                }
                match items.remove(best) {
                    Value::Tuple(t) => t.first().cloned().unwrap_or(Value::Null),
                    other => other,
                }
            }
        }
        ("BitSet", "set") => {
            let idx = args.first()?.as_f64()? as i64;
            if !items.iter().any(|v| v.as_f64() == Some(idx as f64)) {
                items.push(Value::Number(idx as f64));
            }
            mutated = true;
            Value::Null
        }
        ("BitSet", "test") => {
            let idx = args.first()?.as_f64()? as i64;
            Value::Bool(items.iter().any(|v| v.as_f64() == Some(idx as f64)))
        }
        ("RingBuffer", "push") => {
            let cap = match receiver {
                Value::Object(map) => map
                    .get("__cap")
                    .and_then(Value::as_f64)
                    .unwrap_or(items.len() as f64) as usize,
                _ => items.len(),
            };
            if items.len() >= cap && cap > 0 {
                items.remove(0);
            }
            items.push(args.first()?.clone());
            mutated = true;
            Value::Null
        }
        ("RingBuffer", "pop") => {
            mutated = true;
            if items.is_empty() {
                Value::Null
            } else {
                items.remove(0)
            }
        }
        ("RingBuffer", "len" | "length") => Value::Number(items.len() as f64),
        _ => return None,
    };
    let updated = if mutated {
        with_items(receiver, items)
    } else {
        receiver.clone()
    };
    Some((updated, result))
}

pub(super) fn eval_call(
    callee: &Expr,
    args: &[Expr],
    env: &FastMap<String, Value>,
) -> Option<(Option<(String, Value)>, Value)> {
    let mut values = Vec::new();
    for arg in args {
        values.push(expr_to_value_env(arg, env)?);
    }
    match &callee.kind {
        ExprKind::Get(target, method) => {
            if let ExprKind::Variable(name) = &target.kind
                && is_collections_module_name(name)
            {
                let inst = construct_collection(method, &values)?;
                return Some((None, inst));
            }
            let receiver = expr_to_value_env(target, env)?;
            let (updated, result) = eval_method(&receiver, method, &values, args, env)?;
            let writeback = if let ExprKind::Variable(name) = &target.kind {
                Some((name.clone(), updated))
            } else {
                None
            };
            Some((writeback, result))
        }
        _ => None,
    }
}

pub(super) fn apply_call_effects(expr: &Expr, env: &mut FastMap<String, Value>) {
    match &expr.kind {
        ExprKind::Call(callee, args, _) => {
            for arg in args {
                apply_call_effects(arg, env);
            }
            if let Some((Some((name, updated)), _)) = eval_call(callee, args, env) {
                env.insert(name, updated);
            }
        }
        ExprKind::Binary(l, _, r) | ExprKind::Logical(l, _, r) => {
            apply_call_effects(l, env);
            apply_call_effects(r, env);
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Grouping(inner)
        | ExprKind::NonNull(inner)
        | ExprKind::Format(inner, _)
        | ExprKind::Cast(inner, _) => apply_call_effects(inner, env),
        ExprKind::Get(target, _) | ExprKind::OptGet(target, _) => apply_call_effects(target, env),
        ExprKind::Index(target, idx) => {
            apply_call_effects(target, env);
            apply_call_effects(idx, env);
        }
        _ => {}
    }
}

pub(super) fn struct_literal_value(
    name: &str,
    fields: &[(String, Expr)],
    env: &FastMap<String, Value>,
) -> Option<Value> {
    let mut map = ObjectMap::default();
    for (k, v) in fields {
        map.insert(k.clone(), expr_to_value_env(v, env)?);
    }
    map.insert("__struct".into(), Value::Str(name.into()));
    Some(object(map))
}
