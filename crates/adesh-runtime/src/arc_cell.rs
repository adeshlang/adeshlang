//! A captured mutable ARC binding. Its cell owns one ARC word, independent
//! of how many closures retain the cell. The initial word is transferred.
//! A store borrows its source and retains it before releasing the old word.
use std::sync::atomic::{AtomicU64, Ordering};

type Operation = extern "C" fn(u64) -> u64;

#[derive(Debug)]
pub struct ArcCell {
    word: AtomicU64,
    retain: Operation,
    release: Operation,
}

impl ArcCell {
    pub fn new(word: u64, retain: Operation, release: Operation) -> Self {
        Self {
            word: AtomicU64::new(word),
            retain,
            release,
        }
    }

    pub fn load(&self) -> u64 {
        self.word.load(Ordering::Acquire)
    }

    pub fn store(&self, value: u64) -> u64 {
        let next = if value == 0 { 0 } else { (self.retain)(value) };
        if next == 0 && value != 0 {
            return 0;
        }
        let old = self.word.swap(next, Ordering::AcqRel);
        if old != 0 {
            (self.release)(old);
        }
        next
    }
}

impl Drop for ArcCell {
    fn drop(&mut self) {
        let word = *self.word.get_mut();
        if word != 0 {
            (self.release)(word);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_arc_cell_new(word: u64, weak: u64) -> u64 {
    let cell = if weak == 0 {
        ArcCell::new(word, crate::adesh_rt_arc_clone, crate::adesh_rt_arc_drop)
    } else {
        ArcCell::new(word, crate::adesh_rt_weak_clone, crate::adesh_rt_weak_drop)
    };
    crate::aot_store_value(crate::RuntimeValue::ArcCell(std::sync::Arc::new(cell)))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_arc_cell_load(handle: u64) -> u64 {
    crate::with_value(handle, |v| match v {
        crate::RuntimeValue::ArcCell(cell) => cell.load(),
        _ => 0,
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_arc_cell_store(handle: u64, value: u64) -> u64 {
    // Releasing the replaced word can run destructors. Leave the table lock first.
    let cell = crate::with_value(handle, |v| match v {
        crate::RuntimeValue::ArcCell(cell) => Some(cell.clone()),
        _ => None,
    })
    .flatten();
    cell.map_or(0, |cell| cell.store(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    #[test]
    fn replacement_self_assignment_and_final_release() {
        let old = adesh_rt_arc_new(1);
        let observer = adesh_rt_weak_new(old);
        let next = adesh_rt_arc_new(2);
        let cell = aot_arc_cell_new(old, 0);
        assert_eq!(aot_arc_cell_store(cell, old), old);
        assert_eq!(adesh_rt_arc_strong_count(old), 1);
        assert_eq!(aot_arc_cell_store(cell, next), next);
        assert_eq!(adesh_rt_weak_upgrade(observer), 0);
        assert_eq!(adesh_rt_arc_strong_count(next), 2);
        assert_eq!(aot_arc_cell_store(cell, old), 0);
        assert_eq!(aot_arc_cell_load(cell), next);
        release_value(cell);
        assert_eq!(adesh_rt_arc_strong_count(next), 1);
        adesh_rt_arc_drop(next);
        adesh_rt_weak_drop(observer);
    }

    #[test]
    fn weak_replacement_preserves_strong_counts() {
        let old = adesh_rt_arc_new(1);
        let next = adesh_rt_arc_new(2);
        let cell = aot_arc_cell_new(adesh_rt_weak_new(old), 1);
        let observer = adesh_rt_weak_new(next);
        let before = adesh_rt_arc_weak_count(next);
        aot_arc_cell_store(cell, observer);
        assert_eq!(adesh_rt_arc_strong_count(next), 1);
        assert_eq!(adesh_rt_arc_weak_count(next), before + 1);
        release_value(cell);
        assert_eq!(adesh_rt_arc_weak_count(next), before);
        adesh_rt_weak_drop(observer);
        adesh_rt_arc_drop(old);
        adesh_rt_arc_drop(next);
    }
}
