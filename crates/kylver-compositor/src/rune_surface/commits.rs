// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::{FrameCommitMeta, RING_SLOTS};

fn evict_slot(
    retained: &mut Vec<FrameCommitMeta>,
    slot_idx: u32,
    ready: &mut Vec<FrameCommitMeta>,
) {
    retained.retain(|old| {
        if old.slot_idx == slot_idx {
            ready.push(*old);
            false
        } else {
            true
        }
    });
}

pub(crate) fn coalesce_pending_commit(
    pending_commit: &mut Option<FrameCommitMeta>,
    superseded_atlas_commits: &mut Vec<FrameCommitMeta>,
    meta: FrameCommitMeta,
    has_ring: bool,
) -> Vec<FrameCommitMeta> {
    let mut ready_for_frame_done = Vec::new();
    evict_slot(
        superseded_atlas_commits,
        meta.slot_idx,
        &mut ready_for_frame_done,
    );

    if let Some(prev) = pending_commit.replace(meta) {
        let max_retained = RING_SLOTS.saturating_sub(1);
        let can_retain = has_ring
            && max_retained > 0
            && prev.atlas_dirty_y_start < prev.atlas_dirty_y_end
            && prev.slot_idx != meta.slot_idx
            && usize::try_from(prev.slot_idx).is_ok_and(|idx| idx < RING_SLOTS);
        if can_retain {
            evict_slot(
                superseded_atlas_commits,
                prev.slot_idx,
                &mut ready_for_frame_done,
            );
            while superseded_atlas_commits.len() >= max_retained {
                ready_for_frame_done.push(superseded_atlas_commits.remove(0));
            }
            superseded_atlas_commits.push(prev);
        } else {
            ready_for_frame_done.push(prev);
        }
    }

    ready_for_frame_done
}
