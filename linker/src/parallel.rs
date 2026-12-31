//! Work split over threads whose results keep the order of the input.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

thread_local! {
    static THREADS: Cell<usize> = const { Cell::new(0) };
}

/// How many threads the current link may use.
pub(crate) fn threads() -> usize {
    match THREADS.with(Cell::get) {
        0 => std::thread::available_parallelism().map_or(1, usize::from),
        n => n,
    }
}

/// Run `work` with at most `count` threads for the parallel parts in it.
pub(crate) fn with_threads<T>(count: Option<usize>, work: impl FnOnce() -> T) -> T {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            THREADS.with(|threads| threads.set(self.0));
        }
    }
    let _restore = Restore(THREADS.with(|threads| threads.replace(count.unwrap_or(0))));
    work()
}

/// `f` for each item, computed on several threads, in the order of `items`.
pub(crate) fn map<I: Sync, O: Send>(items: &[I], f: impl Fn(&I) -> O + Sync) -> Vec<O> {
    let workers = threads().min(items.len());
    if workers <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<O>>> = items.iter().map(|_| Mutex::new(None)).collect();
    let run = || {
        // Work inside `f` stays on this thread, so nested parts do not start
        // more threads than the link may use.
        THREADS.with(|threads| threads.set(1));
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let result = f(item);
            *results[index].lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(run);
        }
        with_threads(Some(1), run);
    });
    results
        .into_iter()
        .filter_map(|slot| slot.into_inner().unwrap_or_else(|e| e.into_inner()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_keep_their_order() {
        let items: Vec<usize> = (0..1000).collect();
        for count in [1, 2, 7] {
            let doubled = with_threads(Some(count), || map(&items, |i| i * 2));
            assert_eq!(doubled, items.iter().map(|i| i * 2).collect::<Vec<_>>());
        }
    }
}
