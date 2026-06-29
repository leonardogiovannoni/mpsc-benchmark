use crate::lane::LaneId;
use crate::registry::{LaneIndex, LaneRegistry};
use crate::thread_lanes::ThreadLanes;

/// State behind the `Arc` held by both `Consumer` and `Producer`.
pub(crate) struct Shared<T: Send, const N: usize> {
    pub(crate) lanes: LaneRegistry<T, N>,
    thread_lanes: ThreadLanes,
}

impl<T: Send, const N: usize> Shared<T, N> {
    #[cfg(not(feature = "inline-lane"))]
    pub(crate) fn new() -> Self {
        Self {
            lanes: LaneRegistry::new(),
            thread_lanes: ThreadLanes::new(),
        }
    }

    /// Initialize a `Shared` in-place at `ptr`, writing only the small fields.
    /// The big `lanes` array (`[MaybeUninit<...>; MAX_LANES]`) is left
    /// un-written — `MaybeUninit` is valid in any byte state.
    #[cfg(feature = "inline-lane")]
    pub(crate) unsafe fn init_at(ptr: *mut Self) {
        unsafe {
            LaneRegistry::init_at(std::ptr::addr_of_mut!((*ptr).lanes));
            std::ptr::addr_of_mut!((*ptr).thread_lanes).write(ThreadLanes::new());
        }
    }

    #[cold]
    pub(crate) fn acquire_thread_lane(&self, thread_id: usize) -> LaneIndex {
        self.thread_lanes.acquire(thread_id, &self.lanes)
    }

    #[inline]
    pub(crate) fn current_thread_lane(&self, thread_id: usize) -> Option<LaneId> {
        self.thread_lanes.current_lane(thread_id)
    }
}
