//! Safe Rust wrapper over `qb::lockfree::mpsc` for a generated specialization set.
//!
//! This is intentionally a narrow MVP: `T` must be `Copy + Send`, queue capacity is
//! a const generic rounded up to a supported power-of-two specialization, and
//! payload storage is byte-erased into fixed-size C++ slots.

use core::ffi::c_void;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, align_of, size_of};
use std::sync::Arc;

mod ffi {
    include!(concat!(env!("OUT_DIR"), "/ffi.rs"));
}

pub mod mpsc {
    use super::*;

    pub const MIN_CAPACITY: usize = 16;
    pub const MAX_CAPACITY: usize = 524_288;
    pub const MAX_TYPE_SIZE: usize = 256;
    pub const MAX_TYPE_ALIGN: usize = ffi::SLOT_ALIGN;

    pub fn channel_with_producers<T: Copy + Send, const CAPACITY: usize>(
        producers: usize,
    ) -> (Consumer<T, CAPACITY>, Vec<Producer<T, CAPACITY>>) {
        assert!(producers > 0, "producers must be > 0");

        let capacity_bucket = capacity_bucket::<CAPACITY>();
        let size_bucket = size_bucket::<T>();
        assert_type_layout::<T>();

        let raw = unsafe { ffi::create(capacity_bucket, size_bucket, producers) };
        assert!(!raw.is_null(), "qb-rs failed to allocate queue");

        let inner = Arc::new(Inner::<T, CAPACITY> {
            raw,
            _marker: PhantomData,
        });

        let producers = (0..producers)
            .map(|index| Producer {
                inner: Arc::clone(&inner),
                index,
            })
            .collect();

        (
            Consumer {
                inner: Arc::clone(&inner),
                buffer: Vec::new(),
            },
            producers,
        )
    }

    pub struct Producer<T: Copy + Send, const CAPACITY: usize> {
        inner: Arc<Inner<T, CAPACITY>>,
        index: usize,
    }

    unsafe impl<T: Copy + Send, const CAPACITY: usize> Send for Producer<T, CAPACITY> {}

    impl<T: Copy + Send, const CAPACITY: usize> Producer<T, CAPACITY> {
        #[inline(always)]
        pub fn enqueue(&self, item: T) -> bool {
            if exact_layout::<T>() {
                return unsafe {
                    ffi::enqueue_direct(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        self.index,
                        (&item as *const T).cast::<c_void>(),
                    )
                };
            }

            unsafe {
                ffi::enqueue(
                    capacity_bucket::<CAPACITY>(),
                    size_bucket::<T>(),
                    self.inner.raw,
                    self.index,
                    (&item as *const T).cast::<c_void>(),
                    size_of::<T>(),
                )
            }
        }

        #[inline(always)]
        pub fn enqueue_all(&self, items: &[T]) -> bool {
            if items.is_empty() {
                return true;
            }

            let written = if exact_layout::<T>() {
                unsafe {
                    ffi::enqueue_all_direct(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        self.index,
                        items.as_ptr().cast::<c_void>(),
                        items.len(),
                    )
                }
            } else {
                unsafe {
                    ffi::enqueue_all(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        self.index,
                        items.as_ptr().cast::<c_void>(),
                        items.len(),
                        size_of::<T>(),
                        size_of::<T>(),
                    )
                }
            };
            written == items.len()
        }

        #[inline(always)]
        pub fn enqueue_batch(&self, items: &[T]) -> usize {
            if items.is_empty() {
                return 0;
            }

            if exact_layout::<T>() {
                return unsafe {
                    ffi::enqueue_some_direct(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        self.index,
                        items.as_ptr().cast::<c_void>(),
                        items.len(),
                    )
                };
            }

            unsafe {
                ffi::enqueue_some(
                    capacity_bucket::<CAPACITY>(),
                    size_bucket::<T>(),
                    self.inner.raw,
                    self.index,
                    items.as_ptr().cast::<c_void>(),
                    items.len(),
                    size_of::<T>(),
                    size_of::<T>(),
                )
            }
        }

        #[inline]
        pub fn index(&self) -> usize {
            self.index
        }
    }

    pub struct Consumer<T: Copy + Send, const CAPACITY: usize> {
        inner: Arc<Inner<T, CAPACITY>>,
        buffer: Vec<MaybeUninit<T>>,
    }

    unsafe impl<T: Copy + Send, const CAPACITY: usize> Send for Consumer<T, CAPACITY> {}

    impl<T: Copy + Send, const CAPACITY: usize> Consumer<T, CAPACITY> {
        #[inline(always)]
        pub fn dequeue(&mut self) -> Option<T> {
            let mut item = MaybeUninit::<T>::uninit();
            let got = if exact_layout::<T>() {
                unsafe {
                    ffi::dequeue_direct(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        item.as_mut_ptr().cast::<c_void>(),
                        1,
                    )
                }
            } else {
                unsafe {
                    ffi::dequeue(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        item.as_mut_ptr().cast::<c_void>(),
                        1,
                        size_of::<T>(),
                        size_of::<T>(),
                    )
                }
            };
            (got == 1).then(|| unsafe { item.assume_init() })
        }

        #[inline]
        pub fn consume_all<F: FnMut(T)>(&mut self, mut func: F) -> usize {
            self.consume_all_slices(|slice| {
                for &item in slice {
                    func(item);
                }
            })
        }

        /// Consumes all available items using an inline C++ asm blackbox, mirroring the
        /// `do_not_optimize` sink in the raw C++ benchmark. Use this in throughput
        /// benchmarks that want apples-to-apples comparison with the C++ benchmark.
        #[inline(always)]
        pub fn consume_all_blackbox(&mut self) -> usize {
            unsafe {
                ffi::consume_all_blackbox(
                    capacity_bucket::<CAPACITY>(),
                    size_bucket::<T>(),
                    self.inner.raw,
                )
            }
        }

        #[inline(always)]
        pub fn consume_all_slices<F: FnMut(&[T])>(&mut self, mut func: F) -> usize {
            if exact_layout::<T>() {
                return unsafe {
                    ffi::consume_all_direct(
                        capacity_bucket::<CAPACITY>(),
                        size_bucket::<T>(),
                        self.inner.raw,
                        consume_all_trampoline::<T, F>,
                        (&mut func as *mut F).cast::<c_void>(),
                    )
                };
            }

            let max_items = capacity_bucket::<CAPACITY>().max(1);
            if self.buffer.len() < max_items {
                self.buffer.resize_with(max_items, MaybeUninit::uninit);
            }

            let got = unsafe {
                ffi::dequeue(
                    capacity_bucket::<CAPACITY>(),
                    size_bucket::<T>(),
                    self.inner.raw,
                    self.buffer.as_mut_ptr().cast::<c_void>(),
                    max_items,
                    size_of::<T>(),
                    size_of::<T>(),
                )
            };

            if got == 0 {
                return 0;
            }

            let slice =
                unsafe { core::slice::from_raw_parts(self.buffer.as_ptr().cast::<T>(), got) };
            func(slice);
            got
        }
    }

    struct Inner<T: Copy + Send, const CAPACITY: usize> {
        raw: *mut c_void,
        _marker: PhantomData<T>,
    }

    unsafe impl<T: Copy + Send, const CAPACITY: usize> Send for Inner<T, CAPACITY> {}
    unsafe impl<T: Copy + Send, const CAPACITY: usize> Sync for Inner<T, CAPACITY> {}

    impl<T: Copy + Send, const CAPACITY: usize> Drop for Inner<T, CAPACITY> {
        fn drop(&mut self) {
            unsafe { ffi::destroy(capacity_bucket::<CAPACITY>(), size_bucket::<T>(), self.raw) }
        }
    }

    #[inline(always)]
    fn capacity_bucket<const CAPACITY: usize>() -> usize {
        let capacity = CAPACITY.max(MIN_CAPACITY).next_power_of_two();
        assert!(
            capacity <= MAX_CAPACITY,
            "unsupported qb-rs capacity {CAPACITY}; supported range is {MIN_CAPACITY}..={MAX_CAPACITY}"
        );
        capacity
    }

    #[inline(always)]
    fn size_bucket<T>() -> usize {
        let raw_size = size_of::<T>();
        let size = if raw_size == 0 {
            1
        } else {
            raw_size.next_power_of_two()
        };
        assert!(
            size <= MAX_TYPE_SIZE,
            "unsupported qb-rs type size {raw_size}; supported range is 1..={MAX_TYPE_SIZE}"
        );
        size
    }

    #[inline(always)]
    fn assert_type_layout<T>() {
        let align = align_of::<T>();
        assert!(
            align <= MAX_TYPE_ALIGN,
            "unsupported qb-rs type alignment {align}; supported maximum is {MAX_TYPE_ALIGN}"
        );
    }

    #[inline(always)]
    fn exact_layout<T>() -> bool {
        size_of::<T>() == slot_storage_size(size_bucket::<T>()) && align_of::<T>() >= MAX_TYPE_ALIGN
    }

    #[inline(always)]
    fn slot_storage_size(size: usize) -> usize {
        let align = MAX_TYPE_ALIGN;
        ((size + align - 1) / align) * align
    }

    unsafe extern "C" fn consume_all_trampoline<T: Copy + Send, F: FnMut(&[T])>(
        items: *const c_void,
        count: usize,
        context: *mut c_void,
    ) {
        let func = unsafe { &mut *context.cast::<F>() };
        let slice = unsafe { core::slice::from_raw_parts(items.cast::<T>(), count) };
        func(slice);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::thread;

        #[test]
        fn single_thread_single_lane() {
            let (mut consumer, mut producers) = channel_with_producers::<u64, 16>(1);
            let producer = producers.pop().unwrap();
            assert!(producer.enqueue(10));
            assert_eq!(producer.index(), 0);
            assert_eq!(consumer.dequeue(), Some(10));
            assert_eq!(consumer.dequeue(), None);
        }

        #[test]
        fn enqueue_all_is_all_or_nothing() {
            let (mut consumer, mut producers) = channel_with_producers::<u32, 16>(1);
            let producer = producers.pop().unwrap();
            assert!(producer.enqueue_all(&[1; 16]));
            assert!(!producer.enqueue_all(&[2]));

            let mut got = Vec::new();
            consumer.consume_all(|item| got.push(item));
            assert_eq!(got, vec![1; 16]);
        }

        #[test]
        fn enqueue_batch_can_partially_fill() {
            let (mut consumer, mut producers) = channel_with_producers::<u16, 16>(1);
            let producer = producers.pop().unwrap();
            assert!(producer.enqueue_all(&[1; 14]));
            assert_eq!(producer.enqueue_batch(&[2, 3, 4, 5]), 2);

            let mut got = Vec::new();
            consumer.consume_all(|item| got.push(item));
            assert_eq!(got, [vec![1; 14], vec![2, 3]].concat());
        }

        #[test]
        fn works_across_threads() {
            let (mut consumer, producers) = channel_with_producers::<usize, 64>(4);
            let handles: Vec<_> = producers
                .into_iter()
                .enumerate()
                .map(|(thread_id, producer)| {
                    thread::spawn(move || {
                        for i in 0..128 {
                            while !producer.enqueue(thread_id * 1000 + i) {
                                core::hint::spin_loop();
                            }
                        }
                    })
                })
                .collect();

            let mut consumed = 0;
            while consumed < 512 {
                consumed += consumer.consume_all_slices(|slice| {
                    for &item in slice {
                        core::hint::black_box(item);
                    }
                });
                core::hint::spin_loop();
            }

            for handle in handles {
                handle.join().unwrap();
            }
        }

        #[test]
        #[should_panic(expected = "unsupported qb-rs type alignment")]
        fn rejects_overaligned_types() {
            #[repr(align(32))]
            #[derive(Clone, Copy)]
            struct Overaligned;

            let _ = channel_with_producers::<Overaligned, 16>(1);
        }
    }
}
