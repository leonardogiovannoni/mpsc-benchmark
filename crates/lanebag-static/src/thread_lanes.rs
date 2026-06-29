use std::collections::HashMap;
use std::sync::Mutex;

use crate::lane::LaneId;
use crate::registry::{LaneIndex, LaneRegistry};

struct ThreadLane {
    lane_index: LaneIndex,
    lane_id: LaneId,
}

pub(crate) struct ThreadLanes {
    entries: Mutex<HashMap<usize, ThreadLane>>,
}

impl ThreadLanes {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    #[cold]
    pub(crate) fn acquire<T: Send, const N: usize>(
        &self,
        thread_id: usize,
        lanes: &LaneRegistry<T, N>,
    ) -> LaneIndex {
        let mut entries = self
            .entries
            .lock()
            .expect("lanebag-static thread lane map mutex poisoned");

        if let Some(entry) = entries.get(&thread_id) {
            return entry.lane_index;
        }

        let lane_index = lanes.allocate_lane();
        let lane_id = lanes.get(lane_index).id();
        entries.insert(
            thread_id,
            ThreadLane {
                lane_index,
                lane_id,
            },
        );
        lane_index
    }

    #[inline]
    pub(crate) fn current_lane(&self, thread_id: usize) -> Option<LaneId> {
        let entries = self.entries.lock().ok()?;
        Some(entries.get(&thread_id)?.lane_id)
    }
}
