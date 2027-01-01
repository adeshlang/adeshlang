//! How values look in the debugger.

use crate::parsing::ast::{Expr, ExprKind, UserInstance, Value};

/// A variable, a field or an element.
pub struct Entry {
    pub name: String,
    pub value: Result<Value, String>,
    /// The expression that gives it, for a watch or a change.
    pub path: Option<String>,
}

const MAX_TEXT: usize = 400;

pub fn type_of(value: &Value) -> String {
    let name = match value {
        Value::Number(_) | Value::F64(_) => "f64",
        Value::BigInt(_) => "bigint",
        Value::Bool(_) => "bool",
        Value::Char(_) => "char",
        Value::Str(_) => "string",
        Value::Null => "null",
        Value::Array(_) => "array",
        Value::RawArray(element, _) => return format!("[{element}]"),
        Value::DynArray(array) => return format!("[{}]", array.concrete_type),
        Value::Tuple(_) => "tuple",
        Value::Object(fields) => match fields.get("__type__") {
            Some(Value::Str(name)) => return name.clone(),
            _ => "object",
        },
        Value::Set(_) => "set",
        Value::Complex(..) => "complex",
        Value::U8(_) => "u8",
        Value::U16(_) => "u16",
        Value::U32(_) => "u32",
        Value::U64(_) => "u64",
        Value::U128(_) => "u128",
        Value::I8(_) => "i8",
        Value::I16(_) => "i16",
        Value::I32(_) => "i32",
        Value::I64(_) => "i64",
        Value::I128(_) => "i128",
        Value::F32(_) => "f32",
        Value::Function(_)
        | Value::UserFunction(_)
        | Value::BoundNative(..)
        | Value::BoundMethod(..) => "function",
        Value::Struct(_) => "struct",
        Value::Enum(_) | Value::EnumCtor(..) => "enum",
        Value::Interface(_) => "interface",
        Value::Promise(_) => "promise",
        Value::Class(_) | Value::Super(..) => "class",
        Value::Instance(instance) => return instance.class_name.clone(),
        Value::Error(_) => "error",
        Value::Ref(inner, _) => return format!("&{}", type_of(inner)),
        Value::Share(_) => "share",
        Value::Weak(_) | Value::WeakInstance(_) => "weak",
        Value::ArcBinding(_) => return type_of(&value.read_binding()),
        Value::LazyRange(..) => "range",
    };
    name.to_string()
}

/// One line that describes `value`.
pub fn show(value: &Value) -> String {
    let text = match value {
        Value::Array(items) | Value::RawArray(_, items) => list("[", items, "]"),
        Value::DynArray(array) => list("[", &array.data, "]"),
        Value::Tuple(items) => list("(", items, ")"),
        Value::Set(items) => list("{", items, "}"),
        Value::Object(_) | Value::Instance(_) => {
            let fields = children(value, None, 0, 8);
            let shown: Vec<_> = fields
                .iter()
                .map(|field| format!("{}: {}", field.name, short(field)))
                .collect();
            let more = if count(value).is_some_and(|all| all > shown.len()) {
                ", …"
            } else {
                ""
            };
            let name = match value {
                Value::Instance(instance) => format!("{} ", instance.class_name),
                _ => String::new(),
            };
            format!("{name}{{{}{more}}}", shown.join(", "))
        }
        Value::UserFunction(function) => {
            let names: Vec<_> = function.params.iter().map(|p| p.0.as_str()).collect();
            let name = match function.name.as_str() {
                "<anon>" => "",
                name => name,
            };
            format!("fn {name}({})", names.join(", "))
        }
        Value::Str(text) => format!("{text:?}"),
        Value::Char(c) => format!("{c:?}"),
        Value::ArcBinding(_) => show(&value.read_binding()),
        other => crate::execution::runtime_core::format::fmt(other),
    };
    cut(&text.replace('\n', " "))
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

fn short(entry: &Entry) -> String {
    match &entry.value {
        Ok(value) => brief(value),
        Err(text) => text.clone(),
    }
}

/// A nested value: containers only by their size.
fn brief(value: &Value) -> String {
    match value {
        Value::Object(_) => "{…}".to_string(),
        Value::Instance(instance) => format!("{} {{…}}", instance.class_name),
        _ => match count(value) {
            Some(0) => "[]".to_string(),
            Some(count) => format!("[{count} items]"),
            None => show(value),
        },
    }
}

fn list(open: &str, items: &[Value], close: &str) -> String {
    let shown: Vec<_> = items.iter().take(20).map(brief).collect();
    let more = if items.len() > 20 { ", …" } else { "" };
    format!("{open}{}{more}{close}", shown.join(", "))
}

/// How many elements or fields can be opened, if `value` can be opened at all.
pub fn count(value: &Value) -> Option<usize> {
    match value {
        Value::Array(items)
        | Value::RawArray(_, items)
        | Value::Tuple(items)
        | Value::Set(items) => Some(items.len()),
        Value::DynArray(array) => Some(array.data.len()),
        Value::Object(fields) => Some(fields.keys().filter(|key| is_public(key)).count()),
        Value::Instance(instance) => Some(fields_of(instance).len()),
        Value::Ref(inner, _) => count(inner),
        Value::ArcBinding(_) => count(&value.read_binding()),
        _ => None,
    }
}

pub fn is_indexed(value: &Value) -> bool {
    matches!(
        value,
        Value::Array(_)
            | Value::RawArray(..)
            | Value::Tuple(_)
            | Value::Set(_)
            | Value::DynArray(_)
    )
}

/// The fields of an instance. Those with a type of fixed size are not in the map.
fn fields_of(instance: &UserInstance) -> Vec<(String, Value)> {
    let mut names: Vec<String> = Vec::new();
    if let Some(layout) = &instance.layout {
        names.extend(layout.fields.iter().map(|field| field.name.clone()));
    }
    if let Ok(map) = instance.fields.read() {
        let others: Vec<_> = map.keys().map(|key| key.to_string()).collect();
        names.extend(others.into_iter().filter(|key| is_public(key)));
    }
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
        .into_iter()
        .filter_map(|name| {
            let value = instance.get_field(&name)?;
            Some((name, value))
        })
        .collect()
}

fn is_public(key: &str) -> bool {
    !key.starts_with("__")
}

/// `limit` elements or fields of `value` from `start` on.
pub fn children(value: &Value, path: Option<&str>, start: usize, limit: usize) -> Vec<Entry> {
    let items = |items: &[Value], can_index: bool| {
        let page = items.iter().enumerate().skip(start).take(limit);
        page.map(|(index, item)| Entry {
            name: format!("[{index}]"),
            value: Ok(item.clone()),
            path: path
                .filter(|_| can_index)
                .map(|path| format!("{path}[{index}]")),
        })
        .collect()
    };
    let fields = |all: &mut dyn Iterator<Item = (&str, &Value)>| {
        all.skip(start)
            .take(limit)
            .map(|(key, field)| Entry {
                name: key.to_string(),
                value: Ok(field.clone()),
                path: path.map(|path| match is_name(key) {
                    true => format!("{path}.{key}"),
                    false => format!("{path}[{key:?}]"),
                }),
            })
            .collect()
    };
    match value {
        Value::Array(list) | Value::RawArray(_, list) | Value::Tuple(list) => items(list, true),
        Value::DynArray(array) => items(&array.data, true),
        Value::Set(list) => items(list, false),
        Value::Object(map) => {
            let all = map.iter().map(|(key, field)| (key.as_ref(), field));
            fields(&mut all.filter(|(key, _)| is_public(key)))
        }
        Value::Instance(instance) => {
            let all = fields_of(instance);
            fields(&mut all.iter().map(|(key, field)| (key.as_str(), field)))
        }
        Value::Ref(inner, _) => children(inner, path, start, limit),
        Value::ArcBinding(_) => children(&value.read_binding(), path, start, limit),
        _ => Vec::new(),
    }
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(|c: char| c.is_ascii_digit())
        && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Whether evaluating `expression` can change nothing, so that an editor may do
/// it while the pointer rests on the text.
pub fn is_harmless(expression: &Expr) -> bool {
    match &expression.kind {
        ExprKind::Variable(_) | ExprKind::Literal(_) => true,
        ExprKind::Get(target, _) | ExprKind::OptGet(target, _) => is_harmless(target),
        ExprKind::Grouping(inner) | ExprKind::Unary(_, inner) => is_harmless(inner),
        ExprKind::Index(target, index) => is_harmless(target) && is_harmless(index),
        ExprKind::Binary(a, _, b) | ExprKind::Logical(a, _, b) => is_harmless(a) && is_harmless(b),
        _ => false,
    }
}
