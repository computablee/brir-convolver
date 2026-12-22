//! Work shared between threads for a moment, by the thread that needs the result.

use std::panic::resume_unwind;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread::{available_parallelism, scope, Builder};

/// `f` of each item, in the items' order, on no more threads than there are cores.
pub fn in_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    with_threads(Builder::new, items, f)
}

/// The calling thread takes part, so the work is done however few threads macOS will start, even none.
/// (`thread::spawn` and `Scope::spawn` panic when it won't, and a panic ends the app. Use a `Builder` instead.)
fn with_threads<T: Sync, R: Send>(thread: fn() -> Builder, items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    // Each thread takes the next item until there are none left.
    let work = || {
        let mut done = vec![];
        while let Some((i, x)) = Some(next.fetch_add(1, Relaxed)).and_then(|i| Some((i, items.get(i)?))) {
            done.push((i, f(x)));
        }
        done
    };
    let threads = available_parallelism().map_or(1, |n| n.get()).min(items.len());
    let mut all: Vec<(usize, R)> = scope(|s| {
        let helpers: Vec<_> = (1..threads).map_while(|_| thread().spawn_scoped(s, work).ok()).collect();
        let mut all = work();
        for h in helpers {
            all.extend(h.join().unwrap_or_else(|panic| resume_unwind(panic)));
        }
        all
    });
    all.sort_by_key(|(i, _)| *i);
    all.into_iter().map(|(_, y)| y).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_order() {
        let items: Vec<usize> = (0..500).collect();
        assert_eq!(in_parallel(&items, |i| i * 2), (0..1000).step_by(2).collect::<Vec<_>>());
        assert!(in_parallel(&[] as &[usize], |i| *i).is_empty());
    }

    #[test]
    fn finishes_when_no_thread_can_be_started() {
        // No address space has room for this stack, so macOS refuses the thread as it does when it is out of them.
        let refused = || Builder::new().stack_size(1 << 60);
        assert!(refused().spawn(|| ()).is_err(), "this no longer makes macOS refuse a thread");
        let items: Vec<usize> = (0..50).collect();
        assert_eq!(with_threads(refused, &items, |i| i + 1), (1..=50).collect::<Vec<_>>());
    }
}
