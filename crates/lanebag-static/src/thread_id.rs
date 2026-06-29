use std::cell::Cell;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_THREAD_ID: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static THREAD_ID: Cell<Option<NonZeroUsize>> = const { Cell::new(None) };
}

/// Returns a monotonic, never-reused id for the calling thread.
///
/// The ids are intentionally not recycled: producer lane caches use this value
/// to reject stale cache entries when a `Producer` handle moves between threads.
#[inline]
pub(crate) fn get() -> usize {
    THREAD_ID.with(|slot| match slot.get() {
        Some(id) => id.get() - 1,
        None => get_slow(slot),
    })
}

#[cold]
fn get_slow(slot: &Cell<Option<NonZeroUsize>>) -> usize {
    let id = NEXT_THREAD_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("too many lanebag-static threads");
    let id = NonZeroUsize::new(id).expect("lanebag-static thread id counter started at zero");
    slot.set(Some(id));
    id.get() - 1
}
