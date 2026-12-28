//! The fields of an object, in the order they were inserted.
//!
//! Most objects are instances with a few fields. Those are one short vector,
//! which is searched from the start: that is faster than a hash table, and
//! creating or dropping an object costs one allocation. An object that is used
//! as a dictionary becomes an index map once it grows: the entries stay in
//! insertion order, and a hash table finds a name without scanning them.
//!
//! Updating a name keeps its place. Removing a name closes the gap. Inserting
//! that name again appends it.

use crate::RuntimeValue;
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;

/// The name of a field.
#[derive(Clone)]
pub enum Name {
    /// Part of the program: naming a field with it allocates nothing.
    Static(&'static str),
    Owned(String),
}

impl Deref for Name {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        match self {
            Name::Static(name) => name,
            Name::Owned(name) => name,
        }
    }
}

impl Name {
    pub fn as_str(&self) -> &str {
        self
    }

    pub fn into_string(self) -> String {
        match self {
            Name::Static(name) => name.to_string(),
            Name::Owned(name) => name,
        }
    }

    /// Two uses of one name in a program often have the same address.
    #[inline]
    fn is(&self, other: &str) -> bool {
        let name: &str = self;
        name.len() == other.len()
            && (std::ptr::eq(name.as_ptr(), other.as_ptr()) || name.as_bytes() == other.as_bytes())
    }
}

impl From<String> for Name {
    fn from(name: String) -> Self {
        Name::Owned(name)
    }
}

impl From<&'static str> for Name {
    fn from(name: &'static str) -> Self {
        Name::Static(name)
    }
}

impl Borrow<str> for Name {
    fn borrow(&self) -> &str {
        self
    }
}

impl From<&Name> for String {
    fn from(name: &Name) -> Self {
        name.to_string()
    }
}

impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        self
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.is(other)
    }
}

impl Eq for Name {}

impl PartialEq<str> for Name {
    fn eq(&self, other: &str) -> bool {
        self.is(other)
    }
}

impl PartialEq<&str> for Name {
    fn eq(&self, other: &&str) -> bool {
        self.is(other)
    }
}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Self) -> Ordering {
        str::cmp(self, other)
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// Fields in the order they are stored, with the type of an enum value after
/// its tag and payload. Callers that still hold a hash map get that map's
/// order; callers that hold an ordered map keep insertion order.
pub fn in_print_order<'a, V>(
    fields: impl IntoIterator<Item = (&'a String, &'a V)>,
) -> Vec<(&'a String, &'a V)> {
    let mut fields: Vec<_> = fields.into_iter().collect();
    if let Some(at) = fields
        .iter()
        .position(|(name, _)| name.as_str() == "__enum")
    {
        let item = fields.remove(at);
        fields.push(item);
    }
    fields
}

/// The most fields that are kept in a vector.
const MOST_IN_VECTOR: usize = 16;

const EMPTY: u32 = u32::MAX;

/// A map from names to values. Objects and dictionaries iterate in insertion
/// order. A [`crate::RuntimeValue::BTreeMap`] sorts when it is printed or asked
/// for its keys.
#[derive(Clone)]
pub struct FieldMap(Repr);

#[derive(Clone)]
enum Repr {
    /// Insertion order, without duplicates.
    Few(Vec<(Name, RuntimeValue)>),
    Many(Indexed),
}

#[derive(Clone)]
struct Indexed {
    entries: Vec<(Name, RuntimeValue)>,
    buckets: Vec<u32>,
}

fn hash_name(name: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl Indexed {
    fn with_capacity(capacity: usize) -> Self {
        let mut buckets = 8;
        while buckets < capacity.saturating_mul(2) {
            buckets *= 2;
        }
        Self {
            entries: Vec::with_capacity(capacity),
            buckets: vec![EMPTY; buckets],
        }
    }

    fn from_entries(entries: Vec<(Name, RuntimeValue)>) -> Self {
        let mut indexed = Self::with_capacity(entries.len());
        for (name, value) in entries {
            indexed.push(name, value);
        }
        indexed
    }

    fn slot(&self, name: &str) -> usize {
        let mask = self.buckets.len() - 1;
        let mut slot = (hash_name(name) as usize) & mask;
        loop {
            let entry = self.buckets[slot];
            if entry == EMPTY || self.entries[entry as usize].0.is(name) {
                return slot;
            }
            slot = (slot + 1) & mask;
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        if self.buckets.is_empty() {
            return None;
        }
        let entry = self.buckets[self.slot(name)];
        (entry != EMPTY).then_some(entry as usize)
    }

    fn bucket_count(entries: usize) -> usize {
        let mut buckets = 8;
        while buckets < entries.saturating_mul(2).max(8) {
            buckets *= 2;
        }
        buckets
    }

    fn rehash(&mut self) {
        let buckets = Self::bucket_count(self.entries.len());
        self.buckets = vec![EMPTY; buckets];
        for (index, (name, _)) in self.entries.iter().enumerate() {
            let slot = self.slot(name);
            self.buckets[slot] = index as u32;
        }
    }

    fn push(&mut self, name: Name, value: RuntimeValue) {
        if self.buckets.is_empty() || (self.entries.len() + 1) * 2 > self.buckets.len() {
            self.entries.push((name, value));
            self.rehash();
            return;
        }
        let slot = self.slot(&name);
        self.buckets[slot] = self.entries.len() as u32;
        self.entries.push((name, value));
    }

    fn remove_at(&mut self, index: usize) -> RuntimeValue {
        let value = self.entries.remove(index).1;
        self.rehash();
        value
    }
}

impl Default for FieldMap {
    fn default() -> Self {
        Self::new()
    }
}

impl FieldMap {
    pub const fn new() -> Self {
        Self(Repr::Few(Vec::new()))
    }

    pub fn len(&self) -> usize {
        match &self.0 {
            Repr::Few(fields) => fields.len(),
            Repr::Many(fields) => fields.entries.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get<N: AsRef<str> + ?Sized>(&self, name: &N) -> Option<&RuntimeValue> {
        let name = name.as_ref();
        match &self.0 {
            Repr::Few(fields) => fields.iter().find(|(key, _)| key.is(name)).map(|(_, v)| v),
            Repr::Many(fields) => fields.find(name).map(|index| &fields.entries[index].1),
        }
    }

    #[inline]
    pub fn get_mut<N: AsRef<str> + ?Sized>(&mut self, name: &N) -> Option<&mut RuntimeValue> {
        let name = name.as_ref();
        match &mut self.0 {
            Repr::Few(fields) => fields
                .iter_mut()
                .find(|(key, _)| key.is(name))
                .map(|(_, v)| v),
            Repr::Many(fields) => {
                let index = fields.find(name)?;
                Some(&mut fields.entries[index].1)
            }
        }
    }

    pub fn contains_key<N: AsRef<str> + ?Sized>(&self, name: &N) -> bool {
        self.get(name).is_some()
    }

    /// Returns the value that the field had before.
    pub fn insert(&mut self, name: impl Into<Name>, value: RuntimeValue) -> Option<RuntimeValue> {
        let name = name.into();
        if let Some(slot) = self.get_mut(&name) {
            return Some(std::mem::replace(slot, value));
        }
        if let Repr::Few(fields) = &mut self.0
            && fields.len() == MOST_IN_VECTOR
        {
            self.0 = Repr::Many(Indexed::from_entries(std::mem::take(fields)));
        }
        match &mut self.0 {
            Repr::Few(fields) => {
                fields.push((name, value));
                None
            }
            Repr::Many(fields) => {
                fields.push(name, value);
                None
            }
        }
    }

    pub fn remove<N: AsRef<str> + ?Sized>(&mut self, name: &N) -> Option<RuntimeValue> {
        let name = name.as_ref();
        match &mut self.0 {
            Repr::Few(fields) => {
                let at = fields.iter().position(|(key, _)| key.is(name))?;
                Some(fields.remove(at).1)
            }
            Repr::Many(fields) => {
                let index = fields.find(name)?;
                Some(fields.remove_at(index))
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn has_name_with_prefix(&self, prefix: &str) -> bool {
        self.iter().any(|(name, _)| name.starts_with(prefix))
    }

    /// Pairs sorted by name, for a `BTreeMap`.
    pub fn sorted(&self) -> Vec<(&Name, &RuntimeValue)> {
        let mut fields: Vec<_> = self.iter().collect();
        fields.sort_unstable_by(|left, right| left.0.cmp(right.0));
        fields
    }

    pub fn iter(&self) -> Iter<'_> {
        match &self.0 {
            Repr::Few(fields) => Iter::Few(fields.iter()),
            Repr::Many(fields) => Iter::Many(fields.entries.iter()),
        }
    }

    pub fn iter_mut(&mut self) -> IterMut<'_> {
        match &mut self.0 {
            Repr::Few(fields) => IterMut::Few(fields.iter_mut()),
            Repr::Many(fields) => IterMut::Many(fields.entries.iter_mut()),
        }
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &Name> {
        self.iter().map(|(name, _)| name)
    }

    pub fn into_keys(self) -> impl DoubleEndedIterator<Item = String> {
        self.into_iter().map(|(name, _)| name.into_string())
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &RuntimeValue> {
        self.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut RuntimeValue> {
        self.iter_mut().map(|(_, value)| value)
    }
}

impl fmt::Debug for FieldMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl PartialEq for FieldMap {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(name, value)| other.get(name) == Some(value))
    }
}

/// Iterates over the variants of a map with one body.
macro_rules! iterator {
    ($name:ident, [$($life:lifetime)?], $item:ty, $few:ty, $many:ty, $each:expr) => {
        pub enum $name$(<$life>)? {
            Few($few),
            Many($many),
        }

        impl$(<$life>)? Iterator for $name$(<$life>)? {
            type Item = $item;

            fn next(&mut self) -> Option<Self::Item> {
                match self {
                    Self::Few(fields) => fields.next().map($each),
                    Self::Many(fields) => fields.next().map($each),
                }
            }

            fn size_hint(&self) -> (usize, Option<usize>) {
                match self {
                    Self::Few(fields) => fields.size_hint(),
                    Self::Many(fields) => fields.size_hint(),
                }
            }
        }

        impl$(<$life>)? DoubleEndedIterator for $name$(<$life>)? {
            fn next_back(&mut self) -> Option<Self::Item> {
                match self {
                    Self::Few(fields) => fields.next_back().map($each),
                    Self::Many(fields) => fields.next_back().map($each),
                }
            }
        }

        impl$(<$life>)? ExactSizeIterator for $name$(<$life>)? {}
    };
}

iterator!(
    Iter,
    ['a],
    (&'a Name, &'a RuntimeValue),
    std::slice::Iter<'a, (Name, RuntimeValue)>,
    std::slice::Iter<'a, (Name, RuntimeValue)>,
    |(name, value)| (name, value)
);
iterator!(
    IterMut,
    ['a],
    (&'a Name, &'a mut RuntimeValue),
    std::slice::IterMut<'a, (Name, RuntimeValue)>,
    std::slice::IterMut<'a, (Name, RuntimeValue)>,
    |(name, value)| (&*name, value)
);
iterator!(
    IntoIter,
    [],
    (Name, RuntimeValue),
    std::vec::IntoIter<(Name, RuntimeValue)>,
    std::vec::IntoIter<(Name, RuntimeValue)>,
    |field| field
);

impl IntoIterator for FieldMap {
    type Item = (Name, RuntimeValue);
    type IntoIter = IntoIter;
    fn into_iter(self) -> IntoIter {
        match self.0 {
            Repr::Few(fields) => IntoIter::Few(fields.into_iter()),
            Repr::Many(fields) => IntoIter::Many(fields.entries.into_iter()),
        }
    }
}

impl<'a> IntoIterator for &'a FieldMap {
    type Item = (&'a Name, &'a RuntimeValue);
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut FieldMap {
    type Item = (&'a Name, &'a mut RuntimeValue);
    type IntoIter = IterMut<'a>;
    fn into_iter(self) -> IterMut<'a> {
        self.iter_mut()
    }
}

impl<N: Into<Name>> Extend<(N, RuntimeValue)> for FieldMap {
    fn extend<I: IntoIterator<Item = (N, RuntimeValue)>>(&mut self, fields: I) {
        for (name, value) in fields {
            self.insert(name, value);
        }
    }
}

impl<N: Into<Name>> FromIterator<(N, RuntimeValue)> for FieldMap {
    fn from_iter<I: IntoIterator<Item = (N, RuntimeValue)>>(fields: I) -> Self {
        let mut map = Self::new();
        map.extend(fields);
        map
    }
}

impl<N: Into<Name>, const LEN: usize> From<[(N, RuntimeValue); LEN]> for FieldMap {
    fn from(fields: [(N, RuntimeValue); LEN]) -> Self {
        fields.into_iter().collect()
    }
}

impl From<BTreeMap<String, RuntimeValue>> for crate::SharedMap {
    fn from(fields: BTreeMap<String, RuntimeValue>) -> Self {
        FieldMap::from(fields).into()
    }
}

impl<N: Into<Name>> FromIterator<(N, RuntimeValue)> for crate::SharedMap {
    fn from_iter<I: IntoIterator<Item = (N, RuntimeValue)>>(fields: I) -> Self {
        FieldMap::from_iter(fields).into()
    }
}

impl From<BTreeMap<String, RuntimeValue>> for FieldMap {
    fn from(fields: BTreeMap<String, RuntimeValue>) -> Self {
        fields.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printing_keeps_insertion_order_and_puts_the_enum_last() {
        let names = ["b".to_string(), "__struct".to_string(), "a".to_string()];
        let fields = in_print_order(names.iter().map(|name| (name, &())));
        assert_eq!(
            fields
                .iter()
                .map(|(name, ())| name.as_str())
                .collect::<Vec<_>>(),
            ["b", "__struct", "a"]
        );
        let names = ["__enum".to_string(), "value".to_string(), "tag".to_string()];
        let fields = in_print_order(names.iter().map(|name| (name, &())));
        assert_eq!(
            fields
                .iter()
                .map(|(name, ())| name.as_str())
                .collect::<Vec<_>>(),
            ["value", "tag", "__enum"]
        );
    }

    #[test]
    fn it_keeps_insertion_order() {
        let mut map = FieldMap::new();
        map.insert("b", RuntimeValue::Int(1));
        map.insert("a", RuntimeValue::Int(2));
        map.insert("c", RuntimeValue::Int(3));
        map.insert("a", RuntimeValue::Int(9));
        let names: Vec<_> = map.keys().map(|name| name.as_str().to_string()).collect();
        assert_eq!(names, ["b", "a", "c"]);
        assert_eq!(map.get("a"), Some(&RuntimeValue::Int(9)));
        assert_eq!(map.remove("a"), Some(RuntimeValue::Int(9)));
        map.insert("a", RuntimeValue::Int(4));
        let names: Vec<_> = map.keys().map(|name| name.as_str().to_string()).collect();
        assert_eq!(names, ["b", "c", "a"]);
    }

    #[test]
    fn it_matches_a_model_across_the_index() {
        let mut state = 7u64;
        for names in [3, 40] {
            let mut map = FieldMap::new();
            let mut model = BTreeMap::new();
            let mut order = Vec::new();
            for step in 0..2000 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let name = format!("f{}", (state >> 33) % names);
                if (state >> 60).is_multiple_of(3) {
                    assert_eq!(map.remove(&name), model.remove(&name));
                    order.retain(|held| held != &name);
                } else {
                    let value = RuntimeValue::Int(step);
                    if !model.contains_key(&name) {
                        order.push(name.clone());
                    }
                    let old = map.insert(name.clone(), value.clone());
                    assert_eq!(old, model.insert(name, value));
                }
                assert_eq!(map.len(), model.len());
                let fields: Vec<_> = map
                    .iter()
                    .map(|(name, _)| name.as_str().to_string())
                    .collect();
                assert_eq!(fields, order);
                for name in &order {
                    assert_eq!(map.get(name), model.get(name));
                }
            }
            assert_eq!(map, model.into());
        }
    }

    #[test]
    fn a_name_is_its_text() {
        let mut map = FieldMap::from([("a", RuntimeValue::Int(1))]);
        let old = map.insert("a".to_string(), RuntimeValue::Int(2));
        assert_eq!(old, Some(RuntimeValue::Int(1)));
        assert_eq!((map.len(), map.get("a")), (1, Some(&RuntimeValue::Int(2))));
    }
}
