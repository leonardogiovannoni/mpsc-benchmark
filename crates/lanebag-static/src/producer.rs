use std::cell::UnsafeCell;

use crate::lane::{Lane, LaneId};
use crate::shared::Shared;
use triomphe::Arc;

struct LastLaneCache<T: Send, const N: usize> {
    thread_id: usize,
    lane_ptr: *const Lane<T, N>,
}

// SAFETY: `Lane<T, N>` is `Send + Sync`; the raw pointer is valid for the
// lifetime of the channel.  The cache is only accessed from the thread that
// owns the `Producer` handle (`Producer` is `!Sync`).
unsafe impl<T: Send, const N: usize> Send for LastLaneCache<T, N> {}

impl<T: Send, const N: usize> LastLaneCache<T, N> {
    const EMPTY_THREAD_ID: usize = usize::MAX;

    #[inline]
    fn empty() -> Self {
        Self {
            thread_id: Self::EMPTY_THREAD_ID,
            lane_ptr: std::ptr::null(),
        }
    }

    #[inline]
    fn replace(&mut self, thread_id: usize, lane_ptr: *const Lane<T, N>) {
        self.thread_id = thread_id;
        self.lane_ptr = lane_ptr;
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
    last_lane_cache: UnsafeCell<LastLaneCache<T, N>>,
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
                // SAFETY: the cached pointer was obtained from the registry and
                // is valid for the lifetime of the channel.
                return func(unsafe { &*entry.lane_ptr });
            }
        }

        let lane_ptr = self.get_lane_slow(thread_id);
        func(unsafe { &*lane_ptr })
    }

    #[inline]
    fn store_last_lane_cache(&self, thread_id: usize, lane_ptr: *const Lane<T, N>) {
        // SAFETY: see `with_lane`. This mutates only this non-`Sync` producer's
        // private cache.
        unsafe { (&mut *self.last_lane_cache.get()).replace(thread_id, lane_ptr) };
    }

    #[cold]
    fn get_lane_slow(&self, thread_id: usize) -> *const Lane<T, N> {
        let lane_index = self.shared.acquire_thread_lane(thread_id);
        let lane_ptr = self.shared.lanes.get(lane_index) as *const Lane<T, N>;
        self.store_last_lane_cache(thread_id, lane_ptr);
        lane_ptr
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
                // SAFETY: cached pointer is valid for the channel's lifetime.
                return Some(unsafe { &*entry.lane_ptr }.id());
            }
        }

        self.shared.current_thread_lane(thread_id)
    }
}
