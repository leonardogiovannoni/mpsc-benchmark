use std::cell::UnsafeCell;

use crate::lane::{Lane, LaneId};
use crate::registry::LaneIndex;
use crate::shared::Shared;
use triomphe::Arc;

struct LastLaneCache {
    thread_id: usize,
    lane_index: LaneIndex,
}

impl LastLaneCache {
    const EMPTY_THREAD_ID: usize = usize::MAX;

    #[inline]
    fn empty() -> Self {
        Self {
            thread_id: Self::EMPTY_THREAD_ID,
            lane_index: 0,
        }
    }

    #[inline]
    fn replace(&mut self, thread_id: usize, lane_index: LaneIndex) {
        self.thread_id = thread_id;
        self.lane_index = lane_index;
    }
}

/// The sending side of an MPSC channel.
///
/// Lane selection is implicit and thread-local: all `Producer` handles used on
/// the same thread push into the same SPSC lane for this channel. A different
/// thread gets a different lane through the per-thread lane cache. Lanes are
/// never retired in lanebag-static.
pub struct Producer<T: Send, const N: usize> {
    pub(crate) shared: Arc<Shared<T, N>>,
    last_lane_cache: UnsafeCell<LastLaneCache>,
}

impl<T: Send, const N: usize> Clone for Producer<T, N> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            last_lane_cache: UnsafeCell::new(LastLaneCache::empty()),
        }
    }
}

impl<T: Send, const N: usize> Producer<T, N> {
    pub(crate) fn new(shared: Arc<Shared<T, N>>) -> Self {
        Self {
            shared,
            last_lane_cache: UnsafeCell::new(LastLaneCache::empty()),
        }
    }

    fn with_lane<R>(&self, func: impl FnOnce(&Lane<T, N>) -> R) -> R {
        let thread_id = crate::thread_id::get();
        {
            // SAFETY: `Producer` is not `Sync` because it contains this
            // `UnsafeCell`, so this per-handle cache cannot be accessed
            // concurrently through shared references.
            let entry = unsafe { &*self.last_lane_cache.get() };
            if entry.thread_id == thread_id {
                return func(self.shared.lanes.get(entry.lane_index));
            }
        }

        let lane_index = self.get_lane_slow(thread_id);
        func(self.shared.lanes.get(lane_index))
    }

    #[inline]
    fn store_last_lane_cache(&self, thread_id: usize, lane_index: LaneIndex) {
        // SAFETY: see `with_lane`. This mutates only this non-`Sync` producer's
        // private cache.
        unsafe { (&mut *self.last_lane_cache.get()).replace(thread_id, lane_index) };
    }

    #[cold]
    fn get_lane_slow(&self, thread_id: usize) -> LaneIndex {
        let lane_index = self.shared.acquire_thread_lane(thread_id);
        self.store_last_lane_cache(thread_id, lane_index);
        lane_index
    }

    /// Enqueue one item. Returns `false` if this thread's lane is full.
    #[inline]
    pub fn enqueue(&self, item: T) -> bool {
        self.with_lane(|lane| lane.enqueue(item))
    }

    /// Non-consuming enqueue: returns `Err(item)` if this thread's lane is full
    /// so the caller retains ownership and can retry without re-allocating.
    #[inline]
    pub fn try_enqueue(&self, item: T) -> Result<(), T> {
        self.with_lane(|lane| lane.try_enqueue(item))
    }

    /// Enqueue as many items as fit. Returns the count written.
    #[inline]
    pub fn enqueue_batch(&self, items: &[T]) -> usize
    where
        T: Copy,
    {
        self.with_lane(|lane| lane.enqueue_batch(items))
    }

    /// Enqueue all items atomically, or none if there is not enough space.
    #[inline]
    pub fn enqueue_all(&self, items: &[T]) -> bool
    where
        T: Copy,
    {
        self.with_lane(|lane| lane.enqueue_all(items))
    }

    /// Returns the lane id for the current thread, if this thread has already
    /// published a lane in this channel.
    #[inline]
    pub fn current_lane(&self) -> Option<LaneId> {
        let thread_id = crate::thread_id::get();
        {
            // SAFETY: see `with_lane`.
            let entry = unsafe { &*self.last_lane_cache.get() };
            if entry.thread_id == thread_id {
                return Some(self.shared.lanes.get(entry.lane_index).id());
            }
        }

        self.shared.current_thread_lane(thread_id)
    }
}
