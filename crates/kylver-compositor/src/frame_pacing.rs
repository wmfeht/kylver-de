// SPDX-License-Identifier: MIT

mod model;
mod wayland;

pub use model::{
    FIFO_HIDDEN_FALLBACK_INTERVAL, FIFO_STALL_FALLBACK_INTERVAL, FifoClearReason, FramePacingModel,
    InvalidTimestampError, NANOS_PER_SEC, TargetTimestamp, commit_timing_latch_cutoff,
};
pub(crate) use wayland::pre_commit_frame_pacing;
pub use wayland::{
    FifoAppliedBarrierCachedState, FifoCachedState, FramePacingState,
    active_fifo_barrier_id_from_states, has_pending_fifo_set_barrier,
};
