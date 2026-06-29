//! Per-producer SPSC lane with heap-allocated inline ring storage.
//!
//! `Lane<T, N>` holds the write index, read index, and all `N` ring slots
//! inside a single `Box` allocation.  The struct uses `#[repr(C)]` with
//! `Padded64` (align(64)) fields so that:
//!   * `id` lands at offset 0 (8 bytes + 56 bytes implicit padding),
//!   * `write_index` lands at offset 64 (producer-owned cache line),
//!   * `read_index`  lands at offset 128 (consumer-owned cache line),
//!   * `data` (N ring slots) immediately follows at offset 192.
//!
//! `N` is the ring *storage size* (capacity + 1).  The `Box` allocation is
//! performed in `Lane::new()` using in-place initialisation to avoid
//! materialising a large frame on the stack.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::hint::unlikely;

// ── Cache-line padding ────────────────────────────────────────────────────────

/// One `AtomicUsize` on a dedicated 64-byte cache line.
#[repr(C, align(64))]
struct Padded64(AtomicUsize);

// ── ConsumeGuard ──────────────────────────────────────────────────────────────

struct ConsumeGuard<'a> {
    read_index: &'a AtomicUsize,
    current:    usize,
    committed:  bool,
}

impl<'a> ConsumeGuard<'a> {
    #[inline(always)]
    fn new(read_index: &'a AtomicUsize, current: usize) -> Self {
        Self { read_index, current, committed: false }
    }
    #[inline(always)]
    fn commit(mut self, value: usize) {
        self.read_index.store(value, Ordering::Release);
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

// ── LaneId ────────────────────────────────────────────────────────────────────

use std::sync::atomic::AtomicUsize as StdAtomicUsize;

static NEXT_LANE_ID: StdAtomicUsize = StdAtomicUsize::new(0);

/// Stable lane identity assigned monotonically at construction.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LaneId(usize);

impl LaneId {
    #[inline(always)] pub(crate) fn new(v: usize) -> Self { Self(v) }
    #[inline(always)] pub fn as_usize(self) -> usize { self.0 }
}

// ── Lane<T, N> ────────────────────────────────────────────────────────────────

/// One SPSC lane.  `N` = ring storage size = capacity + 1.
///
/// Layout (via `#[repr(C)]` + `Padded64`'s `align(64)`):
/// ```text
///   offset   0 : id           (8 B) + 56 B implicit padding
///   offset  64 : write_index  (64 B)   producer-owned cache line
///   offset 128 : read_index   (64 B)   consumer-owned cache line
///   offset 192 : data         (N × sizeof(slot))
/// ```
#[repr(C)]
pub(crate) struct Lane<T, const N: usize> {
    pub(crate) id:  LaneId,
    write_index:    Padded64,
    read_index:     Padded64,
    data:           [UnsafeCell<MaybeUninit<T>>; N],
}

unsafe impl<T: Send, const N: usize> Send for Lane<T, N> {}
unsafe impl<T: Send, const N: usize> Sync for Lane<T, N> {}

impl<T, const N: usize> Lane<T, N> {
    /// Allocates a new lane on the heap with in-place initialisation.
    /// Returns `Box<Lane<T, N>>` to avoid a large stack frame.
    pub(crate) fn new() -> Box<Self> {
        assert!(N >= 2, "Lane storage size N must be at least 2 (capacity >= 1)");
        let mut boxed = Box::<Self>::new_uninit();
        unsafe { Self::init_at(boxed.as_mut_ptr()); }
        unsafe { boxed.assume_init() }
    }

    /// Initialise a Lane at the given address, in-place.
    ///
    /// # Safety
    /// `ptr` must point to valid, sufficiently aligned, writable memory
    /// of size `size_of::<Lane<T, N>>()`.  The `data` field is left
    /// uninitialised (valid because it is `[UnsafeCell<MaybeUninit<T>>; N]`).
    pub(crate) unsafe fn init_at(ptr: *mut Lane<T, N>) {
        let id = LaneId::new(
            NEXT_LANE_ID
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
                .expect("too many lanebag-static MPSC lanes"),
        );
        // SAFETY: `ptr` points to valid, writable memory.  We write each
        // field through `addr_of_mut!` to avoid creating intermediate
        // references to partially-initialised memory.
        unsafe {
            ptr::addr_of_mut!((*ptr).id).write(id);
            ptr::addr_of_mut!((*ptr).write_index).write(Padded64(AtomicUsize::new(0)));
            ptr::addr_of_mut!((*ptr).read_index).write(Padded64(AtomicUsize::new(0)));
        }
    }

    #[inline(always)] pub(crate) fn id(&self) -> LaneId { self.id }

    #[inline(always)]
    fn nxt(i: usize) -> usize { let n = i + 1; if n >= N { 0 } else { n } }

    #[inline]
    fn write_available(w: usize, r: usize) -> usize {
        let a = r.wrapping_sub(w).wrapping_sub(1);
        if w >= r { a.wrapping_add(N) } else { a }
    }

    #[inline]
    fn ring_copy(&self, w: usize, src: *const T, n: usize) -> usize where T: Copy {
        unsafe {
            if n > N - w {
                let c0 = N - w; let c1 = n - c0;
                ptr::copy_nonoverlapping(src,         self.data[w].get() as *mut T, c0);
                ptr::copy_nonoverlapping(src.add(c0), self.data[0].get() as *mut T, c1);
                w + n - N
            } else {
                ptr::copy_nonoverlapping(src, self.data[w].get() as *mut T, n);
                if w + n == N { 0 } else { w + n }
            }
        }
    }

    // ── Producer side ─────────────────────────────────────────────────────────

    #[inline(always)]
    pub(crate) fn enqueue(&self, item: T) -> bool {
        let w  = self.write_index.0.load(Ordering::Relaxed);
        let nw = Self::nxt(w);
        if nw == self.read_index.0.load(Ordering::Acquire) { return false; }
        unsafe { self.data[w].get().write(MaybeUninit::new(item)) };
        self.write_index.0.store(nw, Ordering::Release);
        true
    }

    #[inline(always)]
    pub(crate) fn try_enqueue(&self, item: T) -> Result<(), T> {
        let w  = self.write_index.0.load(Ordering::Relaxed);
        let nw = Self::nxt(w);
        if nw == self.read_index.0.load(Ordering::Acquire) { return Err(item); }
        unsafe { self.data[w].get().write(MaybeUninit::new(item)) };
        self.write_index.0.store(nw, Ordering::Release);
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn enqueue_batch(&self, items: &[T]) -> usize where T: Copy {
        if items.is_empty() { return 0; }
        let w     = self.write_index.0.load(Ordering::Relaxed);
        let r     = self.read_index.0.load(Ordering::Acquire);
        let avail = Self::write_available(w, r);
        if avail == 0 { return 0; }
        let n  = items.len().min(avail);
        let nw = self.ring_copy(w, items.as_ptr(), n);
        self.write_index.0.store(nw, Ordering::Release);
        n
    }

    #[inline(always)]
    pub(crate) fn enqueue_all(&self, items: &[T]) -> bool where T: Copy {
        if items.is_empty() { return true; }
        let w     = self.write_index.0.load(Ordering::Relaxed);
        let r     = self.read_index.0.load(Ordering::Acquire);
        let avail = Self::write_available(w, r);
        if avail < items.len() { return false; }
        let nw = self.ring_copy(w, items.as_ptr(), items.len());
        self.write_index.0.store(nw, Ordering::Release);
        true
    }

    // ── Consumer side ─────────────────────────────────────────────────────────

    #[inline(always)]
    pub(crate) fn dequeue(&self) -> Option<T> {
        let w = self.write_index.0.load(Ordering::Acquire);
        let r = self.read_index.0.load(Ordering::Relaxed);
        if unlikely(w == r) { return None; }
        let item = unsafe { self.data[r].get().read().assume_init() };
        self.read_index.0.store(Self::nxt(r), Ordering::Release);
        Some(item)
    }

    #[inline(always)]
    pub(crate) fn consume_all<F: FnMut(T)>(&self, mut func: F) -> usize {
        let w = self.write_index.0.load(Ordering::Acquire);
        let r = self.read_index.0.load(Ordering::Relaxed);
        if unlikely(r == w) { return 0; }
        let mut cnt   = 0;
        let mut guard = ConsumeGuard::new(&self.read_index.0, r);
        let end1 = if w > r { w } else { N };
        for i in r..end1 {
            let item = unsafe { self.data[i].get().read().assume_init() };
            guard.current = Self::nxt(i); func(item); cnt += 1;
        }
        if w < r { for i in 0..w {
            let item = unsafe { self.data[i].get().read().assume_init() };
            guard.current = Self::nxt(i); func(item); cnt += 1;
        }}
        guard.commit(w); cnt
    }

    #[inline(always)]
    pub(crate) fn consume_all_slices<F: FnMut(&[T])>(&self, mut func: F) -> usize
    where T: Copy
    {
        let w = self.write_index.0.load(Ordering::Acquire);
        let r = self.read_index.0.load(Ordering::Relaxed);
        if unlikely(r == w) { return 0; }
        let end1  = if w > r { w } else { N };
        let base  = self.data.as_ptr() as *const T;
        unsafe {
            func(std::slice::from_raw_parts(base.add(r), end1 - r));
            if w < r { func(std::slice::from_raw_parts(base, w)); }
        }
        let cnt = if w >= r { w - r } else { N - r + w };
        self.read_index.0.store(w, Ordering::Release);
        cnt
    }

    #[inline(always)]
    pub(crate) fn consume_up_to_slices<F: FnMut(&[T])>(&self, limit: usize, mut func: F) -> usize
    where T: Copy
    {
        if limit == 0 { return 0; }
        let w = self.write_index.0.load(Ordering::Acquire);
        let r = self.read_index.0.load(Ordering::Relaxed);
        if r == w { return 0; }
        let end1  = if w > r { w } else { N };
        let c1    = (end1 - r).min(limit);
        let mut consumed = c1;
        let base  = self.data.as_ptr() as *const T;
        unsafe {
            func(std::slice::from_raw_parts(base.add(r), c1));
            if consumed < limit && w < r {
                let c2 = w.min(limit - consumed);
                func(std::slice::from_raw_parts(base, c2));
                consumed += c2;
            }
        }
        let nr = if r + consumed >= N { r + consumed - N } else { r + consumed };
        self.read_index.0.store(nr, Ordering::Release);
        consumed
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.write_index.0.load(Ordering::Acquire)
            == self.read_index.0.load(Ordering::Acquire)
    }
}

impl<T, const N: usize> Drop for Lane<T, N> {
    fn drop(&mut self) {
        while let Some(item) = self.dequeue() { drop(item); }
    }
}
