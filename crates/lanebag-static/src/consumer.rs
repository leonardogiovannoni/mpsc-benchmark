use std::cell::Cell;
use std::marker::PhantomData;

use triomphe::Arc;

use crate::shared::Shared;

/// The receiving side of an MPSC channel.  Move to the single consumer thread.
pub struct Consumer<T: Send, const N: usize> {
    pub(crate) shared: Arc<Shared<T, N>>,
    not_sync: PhantomData<Cell<()>>,
}

unsafe impl<T: Send, const N: usize> Send for Consumer<T, N> {}

impl<T: Send, const N: usize> Consumer<T, N> {
    pub(crate) fn new(shared: Arc<Shared<T, N>>) -> Self {
        Self {
            shared,
            not_sync: PhantomData,
        }
    }

    /// Drain all items from every active lane, calling `func` for each.
    ///
    /// Returns the total number of items consumed.  FIFO order is preserved
    /// within each lane; across lanes the order is unspecified.
    #[inline]
    pub fn consume_all<F: FnMut(T)>(&self, mut func: F) -> usize {
        let mut count = 0;
        self.shared.lanes.for_each_lane(|lane| {
            count += lane.consume_all(&mut func);
        });
        count
    }

    /// Batch-drain variant delivering available items as contiguous slices.
    #[inline]
    pub fn consume_all_slices<F: FnMut(&[T])>(&self, mut func: F) -> usize
    where
        T: Copy,
    {
        let mut count = 0;
        self.shared.lanes.for_each_lane(|lane| {
            count += lane.consume_all_slices(&mut func);
        });
        count
    }

    /// Batch-drain at most `limit` items across active lanes.
    #[inline]
    pub fn consume_up_to_slices<F: FnMut(&[T])>(&self, limit: usize, mut func: F) -> usize
    where
        T: Copy,
    {
        let mut count = 0;
        self.shared.lanes.for_each_lane(|lane| {
            if count < limit {
                count += lane.consume_up_to_slices(limit - count, &mut func);
            }
        });
        count
    }

    /// Dequeue one item from the first non-empty lane (scan-from-0, early exit).
    #[inline]
    pub fn dequeue(&self) -> Option<T> {
        let count = self.shared.lanes.active_count();
        for index in 0..count {
            let lane = self.shared.lanes.get(index);
            if let Some(item) = lane.dequeue() {
                return Some(item);
            }
        }
        None
    }

    /// `true` when all active lanes are empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        let mut empty = true;
        self.shared.lanes.for_each_lane(|lane| {
            empty &= lane.is_empty();
        });
        empty
    }

    /// Number of lanes published in this channel.
    ///
    #[inline]
    pub fn active_producers(&self) -> usize {
        self.shared.lanes.active_count()
    }
}
