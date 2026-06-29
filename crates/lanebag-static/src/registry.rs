use std::cell::UnsafeCell;
use std::hint::spin_loop;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::hint::unlikely;
use crate::lane::{Lane, LaneId};

#[cfg(not(feature = "inline-lane"))]
pub(crate) const MAX_LANES: usize = 1024;

#[cfg(feature = "inline-lane")]
pub(crate) const MAX_LANES: usize = 128;

pub(crate) type LaneIndex = usize;

// ── Storage ─────────────────────────────────────────────────────────────────
//
// Without `inline-lane`: each slot holds a `Box<Lane<T, N>>` — a pointer to a
// separately heap-allocated lane.  The slot array is 8 × MAX_LANES bytes.
//
// With `inline-lane`: each slot holds a `Lane<T, N>` directly.  The slot array
// is `size_of::<Lane<T, N>>() × MAX_LANES` bytes (~512 KiB × 128 = 64 MiB) so
// it is boxed to avoid stack overflow.

#[cfg(not(feature = "inline-lane"))]
pub(crate) struct LaneRegistry<T: Send, const N: usize> {
    lanes: UnsafeCell<[MaybeUninit<Box<Lane<T, N>>>; MAX_LANES]>,
    next_lane: AtomicUsize,
    published_lanes: AtomicUsize,
}

#[cfg(feature = "inline-lane")]
pub(crate) struct LaneRegistry<T: Send, const N: usize> {
    lanes: UnsafeCell<[MaybeUninit<Lane<T, N>>; MAX_LANES]>,
    next_lane: AtomicUsize,
    published_lanes: AtomicUsize,
}

// SAFETY: each producer reserves a unique slot before writing it, and the single
// consumer reads only slots made visible by `published_lanes`.
unsafe impl<T: Send, const N: usize> Sync for LaneRegistry<T, N> {}

impl<T: Send, const N: usize> LaneRegistry<T, N> {
    #[cfg(not(feature = "inline-lane"))]
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            lanes: UnsafeCell::new([const { MaybeUninit::uninit() }; MAX_LANES]),
            next_lane: AtomicUsize::new(0),
            published_lanes: AtomicUsize::new(0),
        }
    }

    // ── allocate_lane ──────────────────────────────────────────────────────

    /// Initialize a `LaneRegistry` in-place at `ptr`, writing only the small
    /// fields.  The big `lanes` array (`[MaybeUninit<...>; MAX_LANES]`) is
    /// deliberately left un-written — `MaybeUninit` is valid in any byte state.
    #[cfg(feature = "inline-lane")]
    pub(crate) unsafe fn init_at(ptr: *mut Self) {
        use std::sync::atomic::AtomicUsize;
        unsafe {
            ptr::addr_of_mut!((*ptr).next_lane).write(AtomicUsize::new(0));
            ptr::addr_of_mut!((*ptr).published_lanes).write(AtomicUsize::new(0));
        }
    }

    #[cfg(not(feature = "inline-lane"))]
    #[inline]
    pub(crate) fn allocate_lane(&self) -> LaneIndex {
        let index = self.next_lane.fetch_add(1, Ordering::Relaxed);
        assert!(
            index < MAX_LANES,
            "too many lanebag-static MPSC lanes; max is {MAX_LANES}"
        );

        let slots = self.lanes.get().cast::<MaybeUninit<Box<Lane<T, N>>>>();

        // SAFETY: `index` is unique and within bounds. The slot is not visible
        // to the consumer until `published_lanes` is advanced below.
        unsafe {
            slots
                .add(index)
                .write(MaybeUninit::new(Lane::new()))
        };

        while self.published_lanes.load(Ordering::Acquire) != index {
            spin_loop();
        }
        self.published_lanes.store(index + 1, Ordering::Release);

        index
    }

    #[cfg(feature = "inline-lane")]
    #[inline]
    pub(crate) fn allocate_lane(&self) -> LaneIndex {
        let index = self.next_lane.fetch_add(1, Ordering::Relaxed);
        assert!(
            index < MAX_LANES,
            "too many lanebag-static MPSC lanes; max is {MAX_LANES}"
        );

        let slots = self.lanes.get().cast::<MaybeUninit<Lane<T, N>>>();

        // SAFETY: `index` is unique and within bounds.  We initialise the
        // Lane in place — no Box allocation per lane.
        unsafe { Lane::init_at(slots.add(index).cast::<Lane<T, N>>()) };

        while self.published_lanes.load(Ordering::Acquire) != index {
            spin_loop();
        }
        self.published_lanes.store(index + 1, Ordering::Release);

        index
    }

    // ── get ───────────────────────────────────────────────────────────────

    #[cfg(not(feature = "inline-lane"))]
    #[inline]
    pub(crate) fn get(&self, index: LaneIndex) -> &Lane<T, N> {
        debug_assert!(index < self.published_lanes.load(Ordering::Acquire));
        let slots = self.lanes.get().cast::<MaybeUninit<Box<Lane<T, N>>>>();

        // SAFETY: callers receive indexes only after their slots are
        // initialized and published.
        unsafe { (*slots.add(index)).assume_init_ref().as_ref() }
    }

    #[cfg(feature = "inline-lane")]
    #[inline]
    pub(crate) fn get(&self, index: LaneIndex) -> &Lane<T, N> {
        debug_assert!(index < self.published_lanes.load(Ordering::Acquire));
        let slots = self.lanes.get().cast::<MaybeUninit<Lane<T, N>>>();

        // SAFETY: callers receive indexes only after their slots are
        // initialized and published.
        unsafe { (*slots.add(index)).assume_init_ref() }
    }

    // ── iteration ─────────────────────────────────────────────────────────

    /// Returns a slice of raw pointers to the published lanes.
    ///
    /// `Box<Lane>` and `*const Lane` have the same layout (both are non-null
    /// pointers), so the initialized portion of the slot array can be
    /// reinterpreted as `[*const Lane; count]` without a copy.
    #[cfg(not(feature = "inline-lane"))]
    #[inline(always)]
    pub(crate) fn lane_slice(&self) -> &[*const Lane<T, N>] {
        let count = self.published_lanes.load(Ordering::Acquire);
        let slots = self.lanes.get().cast::<MaybeUninit<Box<Lane<T, N>>>>();
        // SAFETY: the first `count` slots are initialized `Box<Lane>` values.
        // `Box<Lane>` has the same bit layout as `*const Lane`.
        unsafe {
            let ptrs = slots as *const MaybeUninit<Box<Lane<T, N>>>
                as *const *const Lane<T, N>;
            std::slice::from_raw_parts(ptrs, count)
        }
    }

    #[cfg(not(feature = "inline-lane"))]
    #[inline(always)]
    pub(crate) fn for_each_lane(&self, mut func: impl FnMut(&Lane<T, N>)) {
        for &lane_ptr in self.lane_slice() {
            // SAFETY: pointers are valid for the registry's lifetime.
            func(unsafe { &*lane_ptr });
        }
    }

    #[cfg(feature = "inline-lane")]
    #[inline(always)]
    pub(crate) fn for_each_lane(&self, mut func: impl FnMut(&Lane<T, N>)) {
        let count = self.published_lanes.load(Ordering::Acquire);
        if unlikely(count == 0) {
            return;
        }
        let slots = self.lanes.get().cast::<MaybeUninit<Lane<T, N>>>();
        for i in 0..count {
            // SAFETY: slots 0..count are initialized and published.
            func(unsafe { (*slots.add(i)).assume_init_ref() });
        }
    }

    #[inline]
    pub(crate) fn active_count(&self) -> usize {
        self.published_lanes.load(Ordering::Acquire)
    }

    pub(crate) fn get_lane_id(&self, index: LaneIndex) -> LaneId {
        self.get(index).id()
    }
}

impl<T: Send, const N: usize> Drop for LaneRegistry<T, N> {
    fn drop(&mut self) {
        let count = *self.published_lanes.get_mut();

        #[cfg(not(feature = "inline-lane"))]
        {
            let slots = self.lanes.get_mut();
            for slot in slots.iter_mut().take(count) {
                // SAFETY: only the first `published_lanes` slots were
                // initialized.
                unsafe { slot.assume_init_drop() };
            }
        }

        #[cfg(feature = "inline-lane")]
        {
            let arr = self.lanes.get_mut();
            for slot in arr.iter_mut().take(count) {
                // SAFETY: only the first `published_lanes` slots were
                // initialized.
                unsafe { slot.assume_init_drop() };
            }
        }
    }
}
