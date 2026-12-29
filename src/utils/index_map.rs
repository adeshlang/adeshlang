//! Insertion-ordered map used for objects and dictionaries.
//!
//! Entries stay in the order they were first inserted. A hash table finds a
//! name without scanning them. Updating a name keeps its place. Removing a
//! name closes the gap, and inserting that name again appends it.
//!
//! The hash is FNV-1a, so the table needs no OS random source. That matters
//! for the same reason the linked runtime cannot use `RandomState`.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Index;

/// FNV-1a, written here so the map does not depend on another hasher.
struct Fnv1a(u64);

impl Hasher for Fnv1a {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}

const EMPTY: u32 = u32::MAX;

type IndexTable = Vec<u32>;

/// A map from keys to values that iterates in insertion order.
#[derive(Clone)]
pub struct IndexMap<K, V> {
    entries: Vec<(K, V)>,
    buckets: IndexTable,
}

impl<K, V> Default for IndexMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> IndexMap<K, V> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            buckets: Vec::new(),
        }
    }

    fn bucket_count(entries: usize) -> usize {
        entries
            .checked_mul(2)
            .and_then(usize::checked_next_power_of_two)
            .expect("map capacity overflow")
            .max(8)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            buckets: if capacity == 0 {
                Vec::new()
            } else {
                vec![EMPTY; Self::bucket_count(capacity)]
            },
        }
    }

    /// Same as [`Self::with_capacity`]. The hasher argument is accepted so
    /// call sites that built a `HashMap` keep compiling.
    pub fn with_capacity_and_hasher<S>(capacity: usize, _hasher: S) -> Self {
        Self::with_capacity(capacity)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.buckets.clear();
    }

    pub fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    pub fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
    }

    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter {
            inner: self.entries.iter(),
        }
    }

    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut {
            inner: self.entries.iter_mut(),
        }
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator {
        self.entries.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator {
        self.entries.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut V> + ExactSizeIterator {
        self.entries.iter_mut().map(|(_, value)| value)
    }

    pub fn into_keys(self) -> impl DoubleEndedIterator<Item = K> + ExactSizeIterator {
        self.entries.into_iter().map(|(key, _)| key)
    }

    pub fn into_values(self) -> impl DoubleEndedIterator<Item = V> + ExactSizeIterator {
        self.entries.into_iter().map(|(_, value)| value)
    }
}

impl<K: Hash + Eq, V> IndexMap<K, V> {
    fn hash_key<Q: Hash + ?Sized>(key: &Q) -> u64 {
        let mut hasher = Fnv1a(0xcbf29ce484222325);
        key.hash(&mut hasher);
        hasher.finish()
    }

    /// Return the existing entry or the vacant probe slot. With an empty
    /// table the first insertion always grows it, so slot zero is unused.
    fn probe<Q>(&self, key: &Q) -> Result<usize, usize>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.buckets.is_empty() {
            return Err(0);
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (Self::hash_key(key) as usize) & mask;
        loop {
            let entry = self.buckets[slot];
            if entry == EMPTY {
                return Err(slot);
            }
            if self.entries[entry as usize].0.borrow() == key {
                return Ok(entry as usize);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn rehash(&mut self) {
        let buckets = Self::bucket_count(self.entries.len());
        self.buckets = vec![EMPTY; buckets];
        let mask = buckets - 1;
        for (index, (key, _)) in self.entries.iter().enumerate() {
            let mut slot = (Self::hash_key(key) as usize) & mask;
            loop {
                if self.buckets[slot] == EMPTY {
                    self.buckets[slot] = index as u32;
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }
    }

    fn find<Q>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.probe(key).ok()
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find(key).map(|index| &self.entries[index].1)
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let index = self.find(key)?;
        Some(&mut self.entries[index].1)
    }

    pub fn get_key_value<Q>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find(key)
            .map(|index| (&self.entries[index].0, &self.entries[index].1))
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.find(key).is_some()
    }

    /// Returns the value that the key had before. A new key is appended.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.entry(key) {
            Entry::Occupied(mut entry) => Some(entry.insert(value)),
            Entry::Vacant(entry) => {
                entry.insert(value);
                None
            }
        }
    }

    /// Removes `key` and closes the gap. Later keys keep their order.
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let index = self.find(key)?;
        let value = self.entries.remove(index).1;
        if self.entries.is_empty() {
            self.buckets.clear();
        } else {
            self.rehash();
        }
        Some(value)
    }

    pub fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&K, &mut V) -> bool,
    {
        // Vec closes gaps even if the callback unwinds. Keep the lookup
        // table in sync on that path too. A value-only edit needs no rehash.
        struct Reindex<'a, K: Hash + Eq, V>(&'a mut IndexMap<K, V>, usize);
        impl<K: Hash + Eq, V> Drop for Reindex<'_, K, V> {
            fn drop(&mut self) {
                if self.0.is_empty() {
                    self.0.buckets.clear();
                } else if self.0.len() != self.1 {
                    self.0.rehash();
                }
            }
        }
        let len = self.len();
        let guard = Reindex(self, len);
        guard.0.entries.retain_mut(|(key, value)| keep(key, value));
    }

    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        match self.probe(&key) {
            Ok(index) => Entry::Occupied(OccupiedEntry { map: self, index }),
            Err(slot) => Entry::Vacant(VacantEntry {
                map: self,
                key,
                slot,
            }),
        }
    }
}

impl<K, V, Q> Index<&Q> for IndexMap<K, V>
where
    K: Hash + Eq + Borrow<Q>,
    Q: Hash + Eq + ?Sized,
{
    type Output = V;

    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<K: Hash + Eq, V: PartialEq> PartialEq for IndexMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}

impl<K: Hash + Eq, V: Eq> Eq for IndexMap<K, V> {}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for IndexMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

pub struct Iter<'a, K, V> {
    inner: std::slice::Iter<'a, (K, V)>,
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(key, value)| (key, value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(key, value)| (key, value))
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

pub struct IterMut<'a, K, V> {
    inner: std::slice::IterMut<'a, (K, V)>,
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(key, value)| (&*key, value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(key, value)| (&*key, value))
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

pub struct IntoIter<K, V> {
    inner: std::vec::IntoIter<(K, V)>,
}

impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K, V> DoubleEndedIterator for IntoIter<K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }
}

impl<K, V> ExactSizeIterator for IntoIter<K, V> {}

impl<K, V> IntoIterator for IndexMap<K, V> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter {
            inner: self.entries.into_iter(),
        }
    }
}

impl<'a, K, V> IntoIterator for &'a IndexMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V> IntoIterator for &'a mut IndexMap<K, V> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K: Hash + Eq, V> Extend<(K, V)> for IndexMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, entries: I) {
        for (key, value) in entries {
            self.insert(key, value);
        }
    }
}

impl<'a, K, V> Extend<(&'a K, &'a V)> for IndexMap<K, V>
where
    K: Hash + Eq + Clone,
    V: Clone,
{
    fn extend<I: IntoIterator<Item = (&'a K, &'a V)>>(&mut self, entries: I) {
        for (key, value) in entries {
            self.insert(key.clone(), value.clone());
        }
    }
}

impl<K: Hash + Eq, V> FromIterator<(K, V)> for IndexMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        let mut map = Self::new();
        map.extend(entries);
        map
    }
}

impl<K: Hash + Eq, V, const N: usize> From<[(K, V); N]> for IndexMap<K, V> {
    fn from(entries: [(K, V); N]) -> Self {
        entries.into_iter().collect()
    }
}

pub enum Entry<'a, K, V> {
    Occupied(OccupiedEntry<'a, K, V>),
    Vacant(VacantEntry<'a, K, V>),
}

impl<'a, K: Hash + Eq, V> Entry<'a, K, V> {
    pub fn or_insert(self, value: V) -> &'a mut V {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(value),
        }
    }

    pub fn or_insert_with<F: FnOnce() -> V>(self, make: F) -> &'a mut V {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(make()),
        }
    }

    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }

    pub fn and_modify<F: FnOnce(&mut V)>(mut self, modify: F) -> Self {
        if let Entry::Occupied(entry) = &mut self {
            modify(entry.get_mut());
        }
        self
    }

    pub fn key(&self) -> &K {
        match self {
            Entry::Occupied(entry) => entry.key(),
            Entry::Vacant(entry) => &entry.key,
        }
    }
}

pub struct OccupiedEntry<'a, K, V> {
    map: &'a mut IndexMap<K, V>,
    index: usize,
}

impl<'a, K, V> OccupiedEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.map.entries[self.index].0
    }

    pub fn get(&self) -> &V {
        &self.map.entries[self.index].1
    }

    pub fn get_mut(&mut self) -> &mut V {
        &mut self.map.entries[self.index].1
    }

    pub fn into_mut(self) -> &'a mut V {
        &mut self.map.entries[self.index].1
    }

    pub fn insert(&mut self, value: V) -> V {
        std::mem::replace(&mut self.map.entries[self.index].1, value)
    }
}

impl<'a, K: Hash + Eq, V> OccupiedEntry<'a, K, V> {
    pub fn remove(self) -> V {
        self.map
            .remove_index(self.index)
            .expect("occupied entry is present")
    }
}

impl<K: Hash + Eq, V> IndexMap<K, V> {
    fn remove_index(&mut self, index: usize) -> Option<V> {
        if index >= self.entries.len() {
            return None;
        }
        let value = self.entries.remove(index).1;
        if self.entries.is_empty() {
            self.buckets.clear();
        } else {
            self.rehash();
        }
        Some(value)
    }
}

pub struct VacantEntry<'a, K, V> {
    map: &'a mut IndexMap<K, V>,
    key: K,
    slot: usize,
}

impl<'a, K: Hash + Eq, V> VacantEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn insert(self, value: V) -> &'a mut V {
        let index = self.map.entries.len();
        assert!(index < EMPTY as usize, "map capacity overflow");
        self.map.entries.push((self.key, value));
        if index >= self.map.buckets.len() / 2 {
            self.map.rehash();
        } else {
            // The vacant entry exclusively borrows the map until insertion.
            self.map.buckets[self.slot] = index as u32;
        }
        &mut self.map.entries[index].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_insertion_order() {
        let mut map = IndexMap::new();
        map.insert("b", 1);
        map.insert("a", 2);
        map.insert("c", 3);
        map.insert("a", 9);
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(map.get("a"), Some(&9));
        assert_eq!(map.remove("a"), Some(9));
        map.insert("a", 4);
        assert_eq!(map.keys().copied().collect::<Vec<_>>(), ["b", "c", "a"]);
    }

    #[test]
    fn equality_ignores_order() {
        let mut left = IndexMap::new();
        left.insert("a", 1);
        left.insert("b", 2);
        let mut right = IndexMap::new();
        right.insert("b", 2);
        right.insert("a", 1);
        assert_eq!(left, right);
    }

    #[test]
    fn retain_keeps_lookups_valid_after_unwind() {
        let mut map = IndexMap::new();
        for i in 0..10 {
            map.insert(i, i);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            map.retain(|k, _| {
                assert_ne!(*k, 5);
                *k != 0
            });
        }));
        assert!(result.is_err());
        assert_eq!(map.get(&0), None);
        for i in 1..10 {
            assert_eq!(map.get(&i), Some(&i));
        }
    }

    #[test]
    fn reserved_insertions_probe_once_even_with_collisions() {
        use std::cell::Cell;
        #[derive(Eq, PartialEq)]
        struct Key<'a>(usize, &'a Cell<usize>);
        impl Hash for Key<'_> {
            fn hash<H: Hasher>(&self, state: &mut H) {
                self.1.set(self.1.get() + 1);
                state.write_u8(0);
            }
        }
        let hashes = Cell::new(0);
        let mut map = IndexMap::with_capacity(32);
        for i in 0..32 {
            if i % 2 == 0 {
                map.insert(Key(i, &hashes), i);
            } else {
                map.entry(Key(i, &hashes)).or_insert(i);
            }
        }
        assert_eq!(hashes.get(), 32);
        assert_eq!(map.insert(Key(4, &hashes), 99), Some(4));
        assert_eq!(map.remove(&Key(6, &hashes)), Some(6));
        assert_eq!(map.get(&Key(31, &hashes)), Some(&31));
        assert_eq!(
            map.keys().map(|k| k.0).collect::<Vec<_>>(),
            (0..32).filter(|i| *i != 6).collect::<Vec<_>>()
        );
    }
}
