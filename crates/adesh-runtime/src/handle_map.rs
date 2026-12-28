//! The map from the handles of one shard to their values.
//!
//! Handles are numbers that count up and are never used twice, and programs
//! cannot choose them. So one multiplication spreads them well enough, and most
//! lookups look at one cell of `cells`. The values are in `entries`, close to
//! each other, and do not move when `cells` grows.

/// The handle 0 is null and never in a table.
const EMPTY: u64 = 0;
const FIRST_CELLS: usize = 16;

#[derive(Clone, Copy)]
struct Cell {
    handle: u64,
    entry: u32,
}

pub(crate) struct HandleMap<T> {
    /// Open addressing with linear probing. The length is zero or a power of
    /// two, and at most half of the cells are in use.
    cells: Vec<Cell>,
    /// 64 minus the binary logarithm of the number of cells.
    shift: u32,
    entries: Vec<Option<T>>,
    /// The entries without a value.
    free: Vec<u32>,
}

impl<T> HandleMap<T> {
    pub(crate) const fn new() -> Self {
        Self {
            cells: Vec::new(),
            shift: 63,
            entries: Vec::new(),
            free: Vec::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len() - self.free.len()
    }

    /// The cell where the search for `handle` starts. The low four bits of a
    /// handle are the number of its shard.
    #[inline]
    fn home(&self, handle: u64) -> usize {
        ((handle >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> self.shift) as usize
    }

    #[inline]
    fn next(&self, cell: usize) -> usize {
        (cell + 1) & (self.cells.len() - 1)
    }

    #[inline]
    fn find(&self, handle: u64) -> Option<usize> {
        let mut at = self.home(handle);
        loop {
            // There is no cell at all in a new map.
            let cell = self.cells.get(at)?;
            if cell.handle == handle {
                return (handle != EMPTY).then_some(at);
            }
            if cell.handle == EMPTY {
                return None;
            }
            at = self.next(at);
        }
    }

    #[inline]
    pub(crate) fn get(&self, handle: &u64) -> Option<&T> {
        let cell = self.find(*handle)?;
        self.entries[self.cells[cell].entry as usize].as_ref()
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, handle: &u64) -> Option<&mut T> {
        let cell = self.find(*handle)?;
        self.entries[self.cells[cell].entry as usize].as_mut()
    }

    /// Add a handle that is not in the map.
    pub(crate) fn insert(&mut self, handle: u64, value: T) {
        debug_assert!(handle != EMPTY && self.find(handle).is_none());
        if self.cells.len() < 2 * (self.len() + 1) {
            self.grow();
        }
        let entry = match self.free.pop() {
            Some(entry) => {
                self.entries[entry as usize] = Some(value);
                entry
            }
            None => {
                let entry = u32::try_from(self.entries.len()).expect("too many live values");
                self.entries.push(Some(value));
                entry
            }
        };
        self.place(Cell { handle, entry });
    }

    fn place(&mut self, cell: Cell) {
        let mut at = self.home(cell.handle);
        while self.cells[at].handle != EMPTY {
            at = self.next(at);
        }
        self.cells[at] = cell;
    }

    #[cold]
    fn grow(&mut self) {
        let empty = Cell {
            handle: EMPTY,
            entry: 0,
        };
        let len = (2 * self.cells.len()).max(FIRST_CELLS);
        let old = std::mem::replace(&mut self.cells, vec![empty; len]);
        self.shift = 64 - len.trailing_zeros();
        for cell in old {
            if cell.handle != EMPTY {
                self.place(cell);
            }
        }
    }

    pub(crate) fn remove(&mut self, handle: &u64) -> Option<T> {
        let mut gap = self.find(*handle)?;
        let entry = self.cells[gap].entry;
        // Close the gap, so that no search stops at it before its goal.
        let mut at = gap;
        loop {
            at = self.next(at);
            let cell = self.cells[at];
            if cell.handle == EMPTY {
                break;
            }
            let mask = self.cells.len() - 1;
            let way_from_home = at.wrapping_sub(self.home(cell.handle)) & mask;
            if way_from_home >= at.wrapping_sub(gap) & mask {
                self.cells[gap] = cell;
                gap = at;
            }
        }
        self.cells[gap].handle = EMPTY;
        self.free.push(entry);
        self.entries[entry as usize].take()
    }

    pub(crate) fn handles(&self) -> impl Iterator<Item = u64> + '_ {
        self.cells
            .iter()
            .map(|cell| cell.handle)
            .filter(|handle| *handle != EMPTY)
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.iter_mut().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_a_map() {
        let mut map = HandleMap::new();
        let mut model = std::collections::BTreeMap::new();
        assert_eq!((map.get(&16).copied(), map.len()), (None, 0));
        assert_eq!(map.remove(&16), None);
        let mut random = 7u64;
        let mut next = 0x5000_0000_0000_0003u64;
        for step in 0..20_000u64 {
            random = random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            // Grow to about 2000 values, then shrink to nothing.
            let limit = if step < 10_000 { 6 } else { 3 };
            if (random >> 40) % 10 < limit {
                next += 16;
                map.insert(next, step);
                model.insert(next, step);
            } else if !model.is_empty() {
                let nth = (random >> 20) as usize % model.len();
                let handle = *model.keys().nth(nth).unwrap();
                assert_eq!(map.remove(&handle), model.remove(&handle));
                assert_eq!(map.get(&handle), None);
                assert_eq!(map.remove(&handle), None);
            }
            assert_eq!(map.len(), model.len());
            if step % 500 == 0 {
                for (handle, value) in &model {
                    assert_eq!(map.get(handle), Some(value));
                    assert_eq!(map.get_mut(handle).copied(), Some(*value));
                }
                let mut handles: Vec<_> = map.handles().collect();
                handles.sort_unstable();
                assert!(handles.iter().eq(model.keys()));
                assert_eq!(map.values_mut().count(), model.len());
            }
        }
        assert_eq!(map.get(&EMPTY), None);
    }

    #[test]
    fn a_removed_value_leaves_at_once() {
        let value = std::rc::Rc::new(());
        let mut map = HandleMap::new();
        map.insert(16, value.clone());
        map.insert(32, value.clone());
        drop(map.remove(&16));
        assert_eq!(std::rc::Rc::strong_count(&value), 2);
        drop(map);
        assert_eq!(std::rc::Rc::strong_count(&value), 1);
    }
}
