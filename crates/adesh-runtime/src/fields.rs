//! The fields of an object, in the order of their names.
//!
//! Most objects are instances with a few fields. Those are one short vector,
//! which is searched from the start: that is faster than a tree, and creating
//! or dropping an object costs one allocation. An object that is used as a
//! dictionary becomes a tree once it grows.

use crate::RuntimeValue;
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Bound, Deref};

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

/// The fields of an object in the order in which every engine prints them: by
/// name, and the type of an enum value after its tag and payload. The order of
/// a hash map depends on how the object was built.
pub fn in_print_order<V, S>(
    fields: &std::collections::HashMap<String, V, S>,
) -> Vec<(&String, &V)> {
    let mut fields: Vec<_> = fields.iter().collect();
    fields.sort_unstable_by_key(|(name, _)| (*name == "__enum", *name));
    fields
}

/// The most fields that are kept in a vector.
const MOST_IN_VECTOR: usize = 16;

/// A map from names to values with the interface of a [`BTreeMap`].
#[derive(Clone)]
pub struct FieldMap(Repr);

#[derive(Clone)]
enum Repr {
    /// Sorted by name, without duplicates.
    Few(Vec<(Name, RuntimeValue)>),
    Many(BTreeMap<Name, RuntimeValue>),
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
            Repr::Many(fields) => fields.len(),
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
            Repr::Many(fields) => fields.get(name),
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
            Repr::Many(fields) => fields.get_mut(name),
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
            self.0 = Repr::Many(std::mem::take(fields).into_iter().collect());
        }
        match &mut self.0 {
            Repr::Few(fields) => {
                let at = fields.partition_point(|(key, _)| *key < name);
                fields.insert(at, (name, value));
                None
            }
            Repr::Many(fields) => fields.insert(name, value),
        }
    }

    pub fn remove<N: AsRef<str> + ?Sized>(&mut self, name: &N) -> Option<RuntimeValue> {
        let name = name.as_ref();
        match &mut self.0 {
            Repr::Few(fields) => {
                let at = fields.iter().position(|(key, _)| key.is(name))?;
                Some(fields.remove(at).1)
            }
            Repr::Many(fields) => fields.remove(name),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub fn has_name_with_prefix(&self, prefix: &str) -> bool {
        match &self.0 {
            Repr::Few(fields) => fields.iter().any(|(name, _)| name.starts_with(prefix)),
            Repr::Many(fields) => fields
                .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
                .next()
                .is_some_and(|(name, _)| name.starts_with(prefix)),
        }
    }

    pub fn iter(&self) -> Iter<'_> {
        match &self.0 {
            Repr::Few(fields) => Iter::Few(fields.iter()),
            Repr::Many(fields) => Iter::Many(fields.iter()),
        }
    }

    pub fn iter_mut(&mut self) -> IterMut<'_> {
        match &mut self.0 {
            Repr::Few(fields) => IterMut::Few(fields.iter_mut()),
            Repr::Many(fields) => IterMut::Many(fields.iter_mut()),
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
        self.len() == other.len() && self.iter().eq(other.iter())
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
                    Self::Many(fields) => fields.next(),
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
                    Self::Many(fields) => fields.next_back(),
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
    std::collections::btree_map::Iter<'a, Name, RuntimeValue>,
    |(name, value)| (name, value)
);
iterator!(
    IterMut,
    ['a],
    (&'a Name, &'a mut RuntimeValue),
    std::slice::IterMut<'a, (Name, RuntimeValue)>,
    std::collections::btree_map::IterMut<'a, Name, RuntimeValue>,
    |(name, value)| (&*name, value)
);
iterator!(
    IntoIter,
    [],
    (Name, RuntimeValue),
    std::vec::IntoIter<(Name, RuntimeValue)>,
    std::collections::btree_map::IntoIter<Name, RuntimeValue>,
    |field| field
);

impl IntoIterator for FieldMap {
    type Item = (Name, RuntimeValue);
    type IntoIter = IntoIter;
    fn into_iter(self) -> IntoIter {
        match self.0 {
            Repr::Few(fields) => IntoIter::Few(fields.into_iter()),
            Repr::Many(fields) => IntoIter::Many(fields.into_iter()),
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

    /// The same operations on a tree, over the size where the form changes.
    #[test]
    fn printing_sorts_by_name_and_puts_the_enum_last() {
        let of = |names: &[&str]| {
            let map: std::collections::HashMap<_, _> =
                names.iter().map(|name| (name.to_string(), ())).collect();
            let fields = in_print_order(&map);
            fields
                .iter()
                .map(|(name, ())| name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(of(&["b", "__struct", "a"]), ["__struct", "a", "b"]);
        assert_eq!(of(&["__enum", "value", "tag"]), ["tag", "value", "__enum"]);
    }

    #[test]
    fn it_is_an_ordered_map() {
        let mut state = 7u64;
        for names in [3, 40] {
            let mut map = FieldMap::new();
            let mut model = BTreeMap::new();
            for step in 0..2000 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let name = format!("f{}", (state >> 33) % names);
                if (state >> 60).is_multiple_of(3) {
                    assert_eq!(map.remove(&name), model.remove(&name));
                } else {
                    let value = RuntimeValue::Int(step);
                    let old = map.insert(name.clone(), value.clone());
                    assert_eq!(old, model.insert(name, value));
                }
                assert_eq!(map.len(), model.len());
                let fields = map.iter().map(|(name, value)| (name.as_str(), value));
                assert!(fields.eq(model.iter().map(|(name, value)| (name.as_str(), value))));
            }
            for name in (0..names).map(|i| format!("f{i}")) {
                assert_eq!(map.get(&name), model.get(&name));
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
