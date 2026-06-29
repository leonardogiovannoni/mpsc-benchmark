//! Single-Producer Single-Consumer lock-free ring buffer.
//!
//! `SpscRingBuffer` is `Sync`, but callers must uphold the SPSC invariant:
//! at most one producer thread may call enqueue methods, and at most one
//! consumer thread may call dequeue/consume methods.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};

#[inline]
#[cold]
fn cold_fn() {}

#[inline]
fn unlikely(b: bool) -> bool {
    if b {
        cold_fn();
    }
    b
}

/// A lock-free Single-Producer Single-Consumer ring buffer with runtime capacity.
pub struct SpscRingBuffer<T> {
    write_index: CachePadded<AtomicUsize>,
    read_index: CachePadded<AtomicUsize>,
    data: Box<[UnsafeCell<MaybeUninit<T>>]>,
}

// SAFETY: values cross threads through the SPSC atomic protocol. Callers must
// uphold the single-producer/single-consumer contract documented on the type.
unsafe impl<T: Send> Send for SpscRingBuffer<T> {}
unsafe impl<T: Send> Sync for SpscRingBuffer<T> {}

impl<T> SpscRingBuffer<T> {
    /// Create a new ring buffer able to hold `capacity` elements.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero.
    pub fn new(capacity: usize) -> Self {
        assert!(capacity >= 1, "SPSC capacity must be at least 1");
        let size = capacity + 1;
        let data = (0..size)
            .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            write_index: CachePadded(AtomicUsize::new(0)),
            read_index: CachePadded(AtomicUsize::new(0)),
            data,
        }
    }

    /// Maximum number of elements the ring buffer can hold.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.data.len() - 1
    }

    #[inline]
    fn storage_size(&self) -> usize {
        self.data.len()
    }

    #[inline]
    fn next_index(&self, index: usize) -> usize {
        let next = index + 1;
        if next >= self.storage_size() { 0 } else { next }
    }

    #[inline]
    fn write_available(write: usize, read: usize, max: usize) -> usize {
        let avail = read.wrapping_sub(write).wrapping_sub(1);
        if write >= read {
            avail.wrapping_add(max)
        } else {
            avail
        }
    }

    /// Enqueue a single item. Returns `false` if the ring buffer is full.
    ///
    /// Must be called only by the single producer.
    #[inline]
    pub fn enqueue(&self, item: T) -> bool {
        let write = self.write_index.0.load(Ordering::Relaxed);
        let next = self.next_index(write);

        if next == self.read_index.0.load(Ordering::Acquire) {
            return false;
        }

        // SAFETY: the single producer owns the current write slot, and `write`
        // is maintained within the backing storage bounds.
        unsafe {
            (*self.data.get_unchecked(write).get()).write(item);
        }

        self.write_index.0.store(next, Ordering::Release);
        true
    }

    /// Enqueue a single item without dropping it on failure.
    #[inline]
    pub fn try_enqueue(&self, item: T) -> Result<(), T> {
        let write = self.write_index.0.load(Ordering::Relaxed);
        let next = self.next_index(write);
        if next == self.read_index.0.load(Ordering::Acquire) {
            return Err(item);
        }

        // SAFETY: same as `enqueue`.
        unsafe { (*self.data.get_unchecked(write).get()).write(item) };
        self.write_index.0.store(next, Ordering::Release);
        Ok(())
    }

    /// Enqueue as many items from `items` as fit in the ring buffer.
    #[inline]
    pub fn enqueue_batch(&self, items: &[T]) -> usize
    where
        T: Copy,
    {
        if items.is_empty() {
            return 0;
        }

        let write = self.write_index.0.load(Ordering::Relaxed);
        let read = self.read_index.0.load(Ordering::Acquire);
        let max = self.storage_size();
        let avail = Self::write_available(write, read, max);

        if avail == 0 {
            return 0;
        }

        let count = items.len().min(avail);
        let new_write;

        // SAFETY: the single producer owns the written slots, and `count <=
        // avail` prevents catching up to `read_index`.
        unsafe {
            if write + count > max {
                let count0 = max - write;
                let count1 = count - count0;
                let dst = self.data.as_ptr().add(write);
                std::ptr::copy_nonoverlapping(items.as_ptr(), (*dst).get() as *mut T, count0);
                let dst = self.data.as_ptr();
                std::ptr::copy_nonoverlapping(
                    items.as_ptr().add(count0),
                    (*dst).get() as *mut T,
                    count1,
                );
                new_write = write + count - max;
            } else {
                let dst = self.data.as_ptr().add(write);
                std::ptr::copy_nonoverlapping(items.as_ptr(), (*dst).get() as *mut T, count);
                new_write = if write + count == max {
                    0
                } else {
                    write + count
                };
            }
        }

        self.write_index.0.store(new_write, Ordering::Release);
        count
    }

    /// Enqueue all of `items` at once, or none if there is insufficient space.
    #[inline]
    pub fn enqueue_all(&self, items: &[T]) -> bool
    where
        T: Copy,
    {
        if items.is_empty() {
            return true;
        }

        let write = self.write_index.0.load(Ordering::Relaxed);
        let read = self.read_index.0.load(Ordering::Acquire);
        let max = self.storage_size();
        let avail = Self::write_available(write, read, max);

        if avail < items.len() {
            return false;
        }

        let count = items.len();
        let new_write;

        // SAFETY: same as `enqueue_batch`.
        unsafe {
            if write + count > max {
                let count0 = max - write;
                let count1 = count - count0;
                let dst = self.data.as_ptr().add(write);
                std::ptr::copy_nonoverlapping(items.as_ptr(), (*dst).get() as *mut T, count0);
                let dst = self.data.as_ptr();
                std::ptr::copy_nonoverlapping(
                    items.as_ptr().add(count0),
                    (*dst).get() as *mut T,
                    count1,
                );
                new_write = write + count - max;
            } else {
                let dst = self.data.as_ptr().add(write);
                std::ptr::copy_nonoverlapping(items.as_ptr(), (*dst).get() as *mut T, count);
                new_write = if write + count == max {
                    0
                } else {
                    write + count
                };
            }
        }

        self.write_index.0.store(new_write, Ordering::Release);
        true
    }

    /// Dequeue a single item. Returns `None` if the ring buffer is empty.
    ///
    /// Must be called only by the single consumer.
    #[inline]
    pub fn dequeue(&self) -> Option<T> {
        let write = self.write_index.0.load(Ordering::Acquire);
        let read = self.read_index.0.load(Ordering::Relaxed);

        if unlikely(write == read) {
            return None;
        }

        // SAFETY: the producer released the write making this slot visible, and
        // the single consumer owns the read slot.
        let item = unsafe { (*self.data[read].get()).assume_init_read() };

        let next = self.next_index(read);
        self.read_index.0.store(next, Ordering::Release);
        Some(item)
    }

    /// Drain all currently available items, calling `func` with each one.
    #[inline]
    pub fn consume_all<F: FnMut(T)>(&self, mut func: F) -> usize {
        let write = self.write_index.0.load(Ordering::Acquire);
        let max = self.storage_size();
        let read = self.read_index.0.load(Ordering::Relaxed);

        if unlikely(read == write) {
            return 0;
        }

        let mut count = 0;
        let mut guard = ConsumeGuard::new(&self.read_index.0, read);
        let end1 = if write > read { write } else { max };
        for i in read..end1 {
            // SAFETY: slots in this range are initialized and visible to the
            // single consumer.
            let item = unsafe { (*self.data.get_unchecked(i).get()).assume_init_read() };
            guard.current = self.next_index(i);
            func(item);
            count += 1;
        }

        if write < read {
            for i in 0..write {
                // SAFETY: slots in this wrapped range are initialized.
                let item = unsafe { (*self.data.get_unchecked(i).get()).assume_init_read() };
                guard.current = self.next_index(i);
                func(item);
                count += 1;
            }
        }

        guard.commit(write);
        count
    }

    /// Calls `func` once per contiguous occupied region with a borrowed slice.
    ///
    /// Requires `T: Copy` because items are observed by shared reference and then
    /// discarded by advancing the read index.
    #[inline]
    pub fn consume_all_slices<F: FnMut(&[T])>(&self, mut func: F) -> usize
    where
        T: Copy,
    {
        let write = self.write_index.0.load(Ordering::Acquire);
        let read = self.read_index.0.load(Ordering::Relaxed);
        if unlikely(read == write) {
            return 0;
        }
        let max = self.storage_size();
        let end1 = if write > read { write } else { max };

        // SAFETY: slots are initialized and `T: Copy` means advancing read_index
        // is sufficient to discard them after `func` returns.
        unsafe {
            let slice1 = std::slice::from_raw_parts(
                self.data.get_unchecked(read).get() as *const MaybeUninit<T> as *const T,
                end1 - read,
            );
            func(slice1);
            if write < read {
                let slice2 = std::slice::from_raw_parts(
                    self.data.get_unchecked(0).get() as *const MaybeUninit<T> as *const T,
                    write,
                );
                func(slice2);
            }
        }

        let count = if write >= read {
            write - read
        } else {
            max - read + write
        };
        self.read_index.0.store(write, Ordering::Release);
        count
    }

    /// Batch-drain at most `limit` items by contiguous borrowed slices.
    #[inline]
    pub fn consume_up_to_slices<F: FnMut(&[T])>(&self, limit: usize, mut func: F) -> usize
    where
        T: Copy,
    {
        if limit == 0 {
            return 0;
        }

        let write = self.write_index.0.load(Ordering::Acquire);
        let read = self.read_index.0.load(Ordering::Relaxed);
        if read == write {
            return 0;
        }

        let max = self.storage_size();
        let end1 = if write > read { write } else { max };
        let count1 = (end1 - read).min(limit);
        let mut consumed = count1;

        // SAFETY: slots in the consumed prefix are initialized; `T: Copy` means
        // observing by shared slice is valid and no destructor is required.
        unsafe {
            let slice1 = std::slice::from_raw_parts(
                self.data.get_unchecked(read).get() as *const MaybeUninit<T> as *const T,
                count1,
            );
            func(slice1);

            if consumed < limit && write < read {
                let count2 = write.min(limit - consumed);
                let slice2 = std::slice::from_raw_parts(
                    self.data.get_unchecked(0).get() as *const MaybeUninit<T> as *const T,
                    count2,
                );
                func(slice2);
                consumed += count2;
            }
        }

        let new_read = if read + consumed >= max {
            read + consumed - max
        } else {
            read + consumed
        };
        self.read_index.0.store(new_read, Ordering::Release);
        consumed
    }

    /// Returns `true` when no items are available for the consumer.
    #[inline]
    pub fn is_empty(&self) -> bool {
        let write = self.write_index.0.load(Ordering::Acquire);
        let read = self.read_index.0.load(Ordering::Acquire);
        write == read
    }
}

impl<T> Drop for SpscRingBuffer<T> {
    fn drop(&mut self) {
        while let Some(item) = self.dequeue() {
            drop(item);
        }
    }
}

#[repr(align(64))]
struct CachePadded<T>(T);

struct ConsumeGuard<'a> {
    read_index: &'a AtomicUsize,
    current: usize,
    committed: bool,
}

impl<'a> ConsumeGuard<'a> {
    #[inline]
    fn new(read_index: &'a AtomicUsize, current: usize) -> Self {
        Self {
            read_index,
            current,
            committed: false,
        }
    }

    #[inline]
    fn commit(mut self, current: usize) {
        self.read_index.store(current, Ordering::Release);
        self.committed = true;
    }
}

impl Drop for ConsumeGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.read_index.store(self.current, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn single_threaded_basic() {
        let rb = SpscRingBuffer::<i32>::new(4);

        assert!(rb.is_empty());
        assert!(rb.enqueue(1));
        assert!(rb.enqueue(2));
        assert!(rb.enqueue(3));
        assert!(rb.enqueue(4));
        assert!(!rb.enqueue(5));

        assert_eq!(rb.dequeue(), Some(1));
        assert_eq!(rb.dequeue(), Some(2));
        assert_eq!(rb.dequeue(), Some(3));
        assert_eq!(rb.dequeue(), Some(4));
        assert_eq!(rb.dequeue(), None);
    }

    #[test]
    fn wrap_around() {
        let rb = SpscRingBuffer::<i32>::new(4);

        for i in 0..4 {
            assert!(rb.enqueue(i));
        }
        for i in 0..2 {
            assert_eq!(rb.dequeue(), Some(i));
        }
        assert!(rb.enqueue(10));
        assert!(rb.enqueue(11));

        let mut out = Vec::new();
        rb.consume_all(|x| out.push(x));
        assert_eq!(out, [2, 3, 10, 11]);
    }

    #[test]
    fn enqueue_batch_partial() {
        let rb = SpscRingBuffer::<i32>::new(4);
        let items = [1i32, 2, 3, 4, 5, 6];
        assert_eq!(rb.enqueue_batch(&items), 4);

        let mut out = Vec::new();
        rb.consume_all(|x| out.push(x));
        assert_eq!(out, [1, 2, 3, 4]);
    }

    #[test]
    fn enqueue_all_atomicity() {
        let rb = SpscRingBuffer::<i32>::new(4);
        assert!(!rb.enqueue_all(&[1, 2, 3, 4, 5]));
        assert!(rb.is_empty());

        assert!(rb.enqueue_all(&[10, 20, 30, 40]));
        let mut out = Vec::new();
        rb.consume_all(|x| out.push(x));
        assert_eq!(out, [10, 20, 30, 40]);
    }

    #[test]
    fn drop_calls_destructors() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static DROPPED: AtomicUsize = AtomicUsize::new(0);

        struct DropCounter;
        impl Drop for DropCounter {
            fn drop(&mut self) {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        }

        {
            let rb = SpscRingBuffer::<DropCounter>::new(4);
            assert!(rb.enqueue(DropCounter));
            assert!(rb.enqueue(DropCounter));
            assert!(rb.enqueue(DropCounter));
        }

        assert_eq!(DROPPED.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn consume_all_advances_moved_item_on_panic() {
        let rb = SpscRingBuffer::<i32>::new(4);
        assert!(rb.enqueue(1));
        assert!(rb.enqueue(2));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rb.consume_all(|item| {
                assert_eq!(item, 1);
                panic!("callback panic");
            });
        }));

        assert!(result.is_err());
        assert_eq!(rb.dequeue(), Some(2));
        assert_eq!(rb.dequeue(), None);
    }

    #[test]
    fn multi_threaded_spsc() {
        const N: usize = 100_000;

        let rb = Arc::new(SpscRingBuffer::<u64>::new(1024));
        let rb_prod = Arc::clone(&rb);
        let producer = thread::spawn(move || {
            let mut sent = 0u64;
            while sent < N as u64 {
                if rb_prod.enqueue(sent) {
                    sent += 1;
                } else {
                    thread::yield_now();
                }
            }
        });

        let mut received = Vec::with_capacity(N);
        while received.len() < N {
            rb.consume_all(|x| received.push(x));
        }

        producer.join().unwrap();
        assert_eq!(received.len(), N);
        for (i, &v) in received.iter().enumerate() {
            assert_eq!(v, i as u64);
        }
    }
}
