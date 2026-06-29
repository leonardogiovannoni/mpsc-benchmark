//! Multiple-Producer Single-Consumer lock-free bag.
//!
//! # Design
//!
//! Each producer thread is transparently assigned a dedicated SPSC lane on the
//! first call to `enqueue`, using a thread-id keyed lane map instead of an
//! explicit producer index:
//!
//! ## Lane assignment
//!
//! `Shared<T>` owns the lane registry and a thread-id to lane map. The current
//! thread gets or creates its lane on first use; the consumer scans published
//! lane handles to drain all lanes.
//!
//! ## Hot path
//!
//! `Producer<T>` itself does not own a lane. After first use on a thread, the
//! hot path is:
//!
//! ```text
//!   Producer last-lane cache   → one thread-id lookup + one `Arc` borrow
//!   lane.enqueue(item)          → lock-free SPSC op
//! ```
//!
//! ```text
//!  Thread 0 / any Producer handle ──► [lane 0] ──┐
//!  Thread 1 / any Producer handle ──► [lane 1] ──┤──► Consumer::consume_all
//!  Thread 2 / any Producer handle ──► [lane 2] ──┘
//! ```
//!
//! # Usage
//!
//! ```rust
//! use lanebag_static::mpsc::channel;
//!
//! let (mut consumer, producer) = channel::<u32, 1024>();
//!
//! let p1 = producer.clone();
//!
//! producer.enqueue(1);
//! p1.enqueue(2);
//!
//! let mut received = Vec::new();
//! consumer.consume_all(|x| received.push(x));
//! assert_eq!(received.len(), 2);
//! ```

pub use crate::consumer::Consumer;
pub use crate::lane::LaneId;
pub use crate::producer::Producer;

use crate::shared::Shared;
use triomphe::Arc;

/// Create an MPSC channel with inline SPSC ring storage.
///
/// `N` is the ring *storage size*, which must equal `capacity + 1`.
/// All lane objects are stored inline in the registry with no heap allocation.
///
/// Producer lanes are created lazily on first `enqueue`.
///
/// Returns `(consumer, producer)`.  Clone `producer` and send each clone to a
/// different thread.
///
/// # Example
/// ```rust
/// // Lane capacity of 1024 → N = 1025
/// use lanebag_static::mpsc::channel;
/// let (mut consumer, producer) = channel::<u32, 1025>();
/// ```
pub fn channel<T: Send, const N: usize>() -> (Consumer<T, N>, Producer<T, N>) {
    #[cfg(not(feature = "inline-lane"))]
    let shared = Arc::new(Shared::new());

    #[cfg(feature = "inline-lane")]
    let shared = {
        // Allocate the `Arc` on the heap with `UniqueArc::new_uninit()` and
        // initialize `Shared` in place — no stack involvement, avoiding
        // stack overflow from the ~64 MiB `[MaybeUninit<Lane>; MAX_LANES]`
        // array.
        use triomphe::UniqueArc;
        use std::mem::MaybeUninit;
        let mut arc: UniqueArc<MaybeUninit<Shared<T, N>>> = UniqueArc::new_uninit();
        unsafe { Shared::init_at(arc.as_ptr() as *mut Shared<T, N>); }
        let arc: UniqueArc<Shared<T, N>> = unsafe { UniqueArc::assume_init(arc) };
        arc.shareable()
    };

    let consumer = Consumer::new(Arc::clone(&shared));
    let producer = Producer::new(shared);
    (consumer, producer)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    use triomphe::Arc;

    #[test]
    fn single_thread_single_lane() {
        let (consumer, producer) = channel::<u32, 9>();
        for i in 0..4u32 {
            assert!(producer.enqueue(i * 10));
        }
        let mut out = Vec::new();
        consumer.consume_all(|x| out.push(x));
        assert_eq!(out, [0, 10, 20, 30]);
        assert!(consumer.active_producers() >= 1);
    }

    #[test]
    fn is_empty() {
        let (consumer, producer) = channel::<i32, 5>();
        assert!(consumer.is_empty());
        producer.enqueue(42);
        assert!(!consumer.is_empty());
        consumer.consume_all(|_| {});
        assert!(consumer.is_empty());
    }

    #[test]
    fn same_thread_producers_share_lane() {
        let (consumer, producer) = channel::<u32, 17>();
        let p1 = producer.clone();

        assert!(producer.enqueue(1));
        assert!(p1.enqueue(2));
        assert_eq!(consumer.active_producers(), 1);

        let mut out = Vec::new();
        consumer.consume_all(|x| out.push(x));
        assert_eq!(out, [1, 2]);
    }

    #[test]
    fn dropping_last_thread_producer_keeps_lane_published() {
        let (consumer, producer) = channel::<u32, 17>();
        let p1 = producer.clone();

        assert!(producer.enqueue(1));
        assert!(p1.enqueue(2));

        let mut out = Vec::new();
        consumer.consume_all(|x| out.push(x));
        assert_eq!(out, [1, 2]);
        assert_eq!(consumer.active_producers(), 1);

        drop(p1);
        assert_eq!(consumer.active_producers(), 1);

        drop(producer);
        assert_eq!(consumer.active_producers(), 1);
    }

    #[test]
    fn dropping_last_thread_producer_keeps_pending_lane_published() {
        let (consumer, producer) = channel::<u32, 17>();

        assert!(producer.enqueue(10));
        assert!(producer.enqueue(20));
        drop(producer);

        assert_eq!(consumer.active_producers(), 1);

        let mut out = Vec::new();
        consumer.consume_all(|x| out.push(x));
        assert_eq!(out, [10, 20]);
        assert_eq!(consumer.active_producers(), 1);
    }

    #[test]
    fn same_thread_channels_do_not_share_lanes() {
        let (consumer_a, producer_a) = channel::<u32, 17>();
        let (consumer_b, producer_b) = channel::<u64, 17>();

        assert!(producer_a.enqueue(10));
        assert!(producer_b.enqueue(20));
        assert!(producer_a.enqueue(30));

        assert_eq!(consumer_a.active_producers(), 1);
        assert_eq!(consumer_b.active_producers(), 1);

        let mut out_a = Vec::new();
        let mut out_b = Vec::new();
        consumer_a.consume_all(|x| out_a.push(x));
        consumer_b.consume_all(|x| out_b.push(x));

        assert_eq!(out_a, [10, 30]);
        assert_eq!(out_b, [20]);
    }

    #[test]
    fn dropped_channel_releases_cached_lane_items() {
        struct CountDrop(Arc<AtomicUsize>);

        impl Drop for CountDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        {
            let (_consumer, producer) = channel::<CountDrop, 17>();
            assert!(producer.enqueue(CountDrop(Arc::clone(&drops))));
        }

        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn sequential_threads_keep_published_lanes() {
        let (consumer, producer) = channel::<u32, 17>();
        for round in 0u32..3 {
            let p = producer.clone();
            thread::spawn(move || assert!(p.enqueue(round * 10)))
                .join()
                .unwrap();
        }
        let mut out = Vec::new();
        consumer.consume_all(|x| out.push(x));
        assert_eq!(out.len(), 3);
        assert_eq!(consumer.active_producers(), 3);
    }

    #[test]
    fn multi_threaded_mpsc() {
        const PRODUCERS: usize = 4;
        const ITEMS_PER_PRODUCER: usize = 25_000;

        let (consumer, producer) = channel::<(usize, usize), 1025>();
        let release_producers = Arc::new(AtomicBool::new(false));

        let handles: Vec<_> = (0..PRODUCERS)
            .map(|id| {
                let p = producer.clone();
                let release_producers = Arc::clone(&release_producers);
                thread::spawn(move || {
                    let mut seq = 0;
                    while seq < ITEMS_PER_PRODUCER {
                        if p.enqueue((id, seq)) {
                            seq += 1;
                        } else {
                            thread::yield_now();
                        }
                    }

                    while !release_producers.load(Ordering::Acquire) {
                        thread::yield_now();
                    }
                })
            })
            .collect();

        let mut counts: HashMap<usize, Vec<usize>> = HashMap::new();
        let expected_total = PRODUCERS * ITEMS_PER_PRODUCER;
        let mut total = 0;
        while total < expected_total {
            total += consumer.consume_all(|(id, seq)| {
                counts.entry(id).or_default().push(seq);
            });
        }

        release_producers.store(true, Ordering::Release);

        for handle in handles {
            handle.join().unwrap();
        }

        for id in 0..PRODUCERS {
            let seqs = counts.get(&id).expect("no items from producer");
            assert_eq!(seqs.len(), ITEMS_PER_PRODUCER);
            for (expected, &actual) in seqs.iter().enumerate() {
                assert_eq!(
                    actual, expected,
                    "producer {id}: expected {expected}, got {actual}"
                );
            }
        }
    }
}
