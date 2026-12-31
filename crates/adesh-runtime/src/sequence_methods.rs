//! Methods of arrays, sets and strings that leave the receiver as it is.
//!
//! The rules are those of the interpreter: positions count characters, except
//! that `indexOf` and `lastIndexOf` of a string return a byte offset.

use crate::native_abi::values_equal;
use crate::{RuntimeValue, SharedVec};
use std::borrow::Cow;

/// `None` if there is no such method.
type Outcome = Option<Result<RuntimeValue, String>>;

fn text(value: &str) -> RuntimeValue {
    RuntimeValue::String(value.to_string())
}

fn position(found: Option<usize>) -> RuntimeValue {
    RuntimeValue::Int(found.map_or(-1, |at| at as i64))
}

/// The part of a sequence of `len` items that `slice(start, end)` names.
/// Negative positions count from the end.
fn slice_range(args: &[RuntimeValue], len: usize) -> std::ops::Range<usize> {
    let at = |index: Option<&RuntimeValue>, missing: usize| match index.and_then(|v| v.as_i64()) {
        Some(n) if n < 0 => len.saturating_sub(n.unsigned_abs() as usize),
        Some(n) => usize::try_from(n).unwrap_or(len).min(len),
        None => missing,
    };
    let start = at(args.first(), 0);
    start..at(args.get(1), len).max(start)
}

fn distinct(items: &SharedVec) -> Vec<RuntimeValue> {
    let mut out: Vec<RuntimeValue> = Vec::new();
    for item in items.iter() {
        if !out.iter().any(|seen| values_equal(seen, item)) {
            out.push(item.clone());
        }
    }
    out
}

/// The elements of an array-like argument, or the argument itself.
fn append_flat(out: &mut Vec<RuntimeValue>, value: &RuntimeValue) {
    match value {
        RuntimeValue::Array(items) => out.extend(items.iter().cloned()),
        other => out.push(other.clone()),
    }
}

/// A number of the program: whole results stay integers.
fn sum(items: &SharedVec) -> Result<RuntimeValue, String> {
    let is_whole = |v: &RuntimeValue| {
        !matches!(
            v,
            RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_)
        )
    };
    if items.iter().all(is_whole) {
        let mut total = 0i64;
        for item in items.iter() {
            let number = item.as_i64().ok_or("sum requires numeric elements")?;
            total = total.checked_add(number).ok_or("integer overflow")?;
        }
        return Ok(RuntimeValue::Int(total));
    }
    let mut total = 0.0;
    for item in items.iter() {
        total += item.as_f64().ok_or("sum requires numeric elements")?;
    }
    Ok(RuntimeValue::F64(total))
}

/// The smallest or largest number among the elements, as it is stored.
fn extreme(items: &SharedVec, largest: bool) -> Result<RuntimeValue, String> {
    let mut best: Option<(f64, &RuntimeValue)> = None;
    for item in items.iter() {
        let Some(number) = item.as_f64() else {
            continue;
        };
        let is_better = best.is_none_or(|(held, _)| {
            if largest {
                number > held
            } else {
                number < held
            }
        });
        if is_better {
            best = Some((number, item));
        }
    }
    best.map(|(_, item)| item.clone())
        .ok_or_else(|| "min/max requires numeric elements".to_string())
}

pub(crate) fn array_method(items: &SharedVec, method: &str, args: &[RuntimeValue]) -> Outcome {
    let array = |items: Vec<RuntimeValue>| RuntimeValue::Array(items.into());
    let is_searched = |item: &RuntimeValue| args.first().is_some_and(|s| values_equal(item, s));
    Some(Ok(match method {
        "first" => items.first().cloned().unwrap_or(RuntimeValue::Null),
        "last" => items.last().cloned().unwrap_or(RuntimeValue::Null),
        "isEmpty" | "is_empty" => RuntimeValue::Bool(items.is_empty()),
        "slice" => array(items[slice_range(args, items.len())].to_vec()),
        "indexOf" => position(items.iter().position(is_searched)),
        "lastIndexOf" => position(items.iter().rposition(is_searched)),
        "includes" | "contains" => RuntimeValue::Bool(items.iter().any(is_searched)),
        "concat" => {
            let mut out = items.to_vec();
            for arg in args {
                append_flat(&mut out, arg);
            }
            array(out)
        }
        "flat" => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                append_flat(&mut out, item);
            }
            array(out)
        }
        "distinct" => array(distinct(items)),
        "toSet" => RuntimeValue::Set(distinct(items).into()),
        "toTuple" => RuntimeValue::Tuple(items.clone()),
        "toString" => RuntimeValue::String(RuntimeValue::Array(items.clone()).as_string()),
        "sum" => return Some(sum(items)),
        "min" | "max" => return Some(extreme(items, method == "max")),
        _ => return None,
    }))
}

pub(crate) fn set_method(items: &SharedVec, method: &str, args: &[RuntimeValue]) -> Outcome {
    let holds = |set: &SharedVec, item: &RuntimeValue| set.iter().any(|x| values_equal(x, item));
    let only_in = |set: &SharedVec, other: &SharedVec| -> Vec<RuntimeValue> {
        set.iter().filter(|v| !holds(other, v)).cloned().collect()
    };
    match method {
        "toArray" => return Some(Ok(RuntimeValue::Array(items.clone()))),
        "union"
        | "intersection"
        | "difference"
        | "symmetricDifference"
        | "symmetric_difference"
        | "isSubsetOf"
        | "is_subset_of"
        | "isSupersetOf"
        | "is_superset_of" => {}
        _ => return None,
    }
    let Some(RuntimeValue::Set(other) | RuntimeValue::Array(other)) = args.first() else {
        return Some(Err(format!("{method} expects set or array")));
    };
    let set = |items: Vec<RuntimeValue>| RuntimeValue::Set(items.into());
    Some(Ok(match method {
        "union" => {
            let mut out = items.clone();
            out.extend(only_in(other, items));
            set(distinct(&out))
        }
        "intersection" => set(items.iter().filter(|v| holds(other, v)).cloned().collect()),
        "difference" => set(only_in(items, other)),
        "isSubsetOf" | "is_subset_of" => RuntimeValue::Bool(items.iter().all(|v| holds(other, v))),
        "isSupersetOf" | "is_superset_of" => {
            RuntimeValue::Bool(other.iter().all(|v| holds(items, v)))
        }
        _ => {
            let mut out = only_in(items, other);
            out.extend(only_in(other, items));
            set(out)
        }
    }))
}

/// The most text that `repeat` and the padding methods make.
const MAX_TEXT_BYTES: usize = 1 << 31;

fn padding(s: &str, args: &[RuntimeValue]) -> Result<String, String> {
    let width = args
        .first()
        .and_then(RuntimeValue::as_i64)
        .ok_or("padding width must be numeric")?;
    let fill = match args.get(1) {
        Some(RuntimeValue::String(fill)) if !fill.is_empty() => fill.as_str(),
        _ => " ",
    };
    let missing = usize::try_from(width)
        .unwrap_or(0)
        .saturating_sub(s.chars().count());
    if missing > MAX_TEXT_BYTES {
        return Err("string is too long".to_string());
    }
    Ok(fill.chars().cycle().take(missing).collect())
}

/// The methods of a string that look for `pattern` in it.
pub(crate) fn search(s: &str, method: &str, pattern: &str) -> Option<RuntimeValue> {
    Some(match method {
        "includes" | "contains" => RuntimeValue::Bool(s.contains(pattern)),
        "startsWith" => RuntimeValue::Bool(s.starts_with(pattern)),
        "endsWith" => RuntimeValue::Bool(s.ends_with(pattern)),
        "indexOf" => position(s.find(pattern)),
        "lastIndexOf" => position(s.rfind(pattern)),
        _ => return None,
    })
}

/// `s.split(pattern)`.
pub(crate) fn split(s: &str, pattern: &str) -> RuntimeValue {
    let mut chars = pattern.chars();
    let parts: Vec<RuntimeValue> = match (chars.next(), chars.next()) {
        // Looking for one character is cheaper than looking for a text.
        (Some(c), None) => {
            let mut parts = Vec::with_capacity(4);
            parts.extend(s.split(c).map(text));
            parts
        }
        _ => s.split(pattern).map(text).collect(),
    };
    RuntimeValue::Array(parts.into())
}

/// Where character number `at` starts, or the end.
fn start_of_char(s: &str, at: usize) -> usize {
    match s.as_bytes().get(..at) {
        // Characters of one byte each, so another one starts there.
        Some(before) if before.is_ascii() => at,
        _ => s.char_indices().nth(at).map_or(s.len(), |(at, _)| at),
    }
}

/// The methods of a string that give a part of it.
pub(crate) fn part<'a>(
    s: &'a str,
    method: &str,
    args: &[RuntimeValue],
) -> Result<Option<&'a str>, &'static str> {
    let range = match method {
        "trim" => return Ok(Some(s.trim())),
        "trimStart" => return Ok(Some(s.trim_start())),
        "trimEnd" => return Ok(Some(s.trim_end())),
        "slice" => slice_range(args, s.chars().count()),
        "substring" | "substr" => {
            let at = |v: &RuntimeValue| usize::try_from(v.as_i64().unwrap_or(0)).unwrap_or(0);
            let start = args.first().map_or(0, at);
            start..args.get(1).map_or(usize::MAX, at).max(start)
        }
        "charAt" => {
            let index = args.first().and_then(RuntimeValue::as_i64);
            let index = index.ok_or("charAt index must be number")?;
            // A negative index is no position, as in the interpreter.
            let index = usize::try_from(index).unwrap_or(0);
            index..index.saturating_add(1)
        }
        _ => return Ok(None),
    };
    let rest = &s[start_of_char(s, range.start)..];
    Ok(Some(&rest[..start_of_char(rest, range.len())]))
}

pub(crate) fn string_method(s: &str, method: &str, args: &[RuntimeValue]) -> Outcome {
    let argument = |at: usize| match args.get(at) {
        Some(RuntimeValue::String(text)) => Ok(Cow::Borrowed(text.as_str())),
        Some(RuntimeValue::Char(c)) => Ok(Cow::Owned(c.to_string())),
        Some(_) => Err(format!("{method} requires a string")),
        None => Err(format!("{method} requires an argument")),
    };
    let every = |test: fn(char) -> bool| !s.is_empty() && s.chars().all(test);
    let run = || -> Result<Option<RuntimeValue>, String> {
        if let Some(part) = part(s, method, args)? {
            return Ok(Some(text(part)));
        }
        Ok(Some(match method {
            "len" | "length" => RuntimeValue::Int(s.chars().count() as i64),
            "isEmpty" | "is_empty" => RuntimeValue::Bool(s.is_empty()),
            "toLowerCase" => RuntimeValue::String(s.to_lowercase()),
            "toUpperCase" => RuntimeValue::String(s.to_uppercase()),
            "capitalize" => {
                let mut rest = s.chars();
                let first = rest.next().map(|c| c.to_uppercase().collect::<String>());
                RuntimeValue::String(first.unwrap_or_default() + rest.as_str())
            }
            "reverse" => RuntimeValue::String(s.chars().rev().collect()),
            "toString" => text(s),
            "chars" => RuntimeValue::Array(s.chars().map(RuntimeValue::Char).collect()),
            "lines" => RuntimeValue::Array(s.lines().map(text).collect()),
            "split" => split(s, &argument(0)?),
            "replace" => RuntimeValue::String(s.replacen(&*argument(0)?, &argument(1)?, 1)),
            "includes" | "contains" | "startsWith" | "endsWith" | "indexOf" | "lastIndexOf" => {
                return Ok(search(s, method, &argument(0)?));
            }
            "isAscii" | "is_ascii" => RuntimeValue::Bool(s.is_ascii()),
            "isNumeric" | "is_numeric" => RuntimeValue::Bool(every(char::is_numeric)),
            "isAlphabetic" | "is_alphabetic" => RuntimeValue::Bool(every(char::is_alphabetic)),
            "isAlphanumeric" | "is_alphanumeric" => {
                RuntimeValue::Bool(every(char::is_alphanumeric))
            }
            "repeat" => {
                let count = args
                    .first()
                    .and_then(RuntimeValue::as_i64)
                    .ok_or("repeat count must be number")?;
                let count = usize::try_from(count).unwrap_or(0);
                if s.len().saturating_mul(count) > MAX_TEXT_BYTES {
                    return Err("string is too long".to_string());
                }
                RuntimeValue::String(s.repeat(count))
            }
            "padStart" => RuntimeValue::String(padding(s, args)? + s),
            "padEnd" => RuntimeValue::String(s.to_string() + &padding(s, args)?),
            _ => return Ok(None),
        }))
    };
    run().transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeValue as V;

    #[test]
    fn split_gives_the_parts_of_str_split() {
        for s in ["", "a", "a b  c ", "é,ü,,日", "a--b--"] {
            for pattern in ["", " ", ",", "é", "--", "x"] {
                let want: Vec<V> = s.split(pattern).map(text).collect();
                let got = of(s, "split", &[text(pattern)]);
                assert_eq!(format!("{got:?}"), format!("{:?}", V::Array(want.into())));
            }
        }
    }

    fn of(s: &str, method: &str, args: &[V]) -> V {
        string_method(s, method, args).unwrap().unwrap()
    }

    #[test]
    fn positions_count_characters() {
        let s = "äbcdé";
        assert_eq!(of(s, "slice", &[V::Int(-2)]), text("dé"));
        assert_eq!(of(s, "slice", &[V::Int(3), V::Int(1)]), text(""));
        assert_eq!(of(s, "slice", &[V::Int(i64::MIN), V::Int(1)]), text("ä"));
        assert_eq!(of(s, "substring", &[V::Int(1), V::Int(3)]), text("bc"));
        assert_eq!(of(s, "charAt", &[V::Int(4)]), text("é"));
        assert_eq!(of(s, "charAt", &[V::Int(i64::MAX)]), text(""));
        assert_eq!(of(s, "padStart", &[V::Int(7), text("xy")]), text("xyäbcdé"));
    }

    #[test]
    fn slices_stay_inside_the_array() {
        let items: SharedVec = vec![V::Int(1), V::Int(2), V::Int(3)].into();
        let slice = |a: i64, b: i64| array_method(&items, "slice", &[V::Int(a), V::Int(b)]);
        let of = |v: &[i64]| Some(Ok(V::Array(v.iter().map(|&n| V::Int(n)).collect())));
        assert_eq!(slice(1, 3), of(&[2, 3]));
        assert_eq!(slice(-2, i64::MAX), of(&[2, 3]));
        assert_eq!(slice(5, 9), of(&[]));
        assert_eq!(slice(2, 1), of(&[]));
        assert_eq!(slice(i64::MIN, -1), of(&[1, 2]));
    }

    #[test]
    fn a_huge_text_is_an_error() {
        assert!(
            string_method("ab", "repeat", &[V::Int(i64::MAX)])
                .unwrap()
                .is_err()
        );
        assert!(
            string_method("ab", "padEnd", &[V::Int(i64::MAX)])
                .unwrap()
                .is_err()
        );
    }
}
