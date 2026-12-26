// SPDX-License-Identifier: MIT

//! Ring attachment, frame validation, coalescing and acknowledgements.

use std::os::fd::OwnedFd;

use kylver_gpu::PanelId;
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, ShmRingReader},
    wayland::server::kylver_shell_panel_v1::KylverShellPanelV1,
};
use smithay::reexports::wayland_server::Resource;
use tracing::{debug, warn};

use super::{
    ShellPanelRecord, ShellProtocolState,
    panel::{DamageTarget, mark_dirty},
};
use crate::state::KylverState;

impl ShellProtocolState {
    /// Returns `true` if any visible panel requested another animation frame on its latest commit.
    #[must_use]
    pub fn any_wants_next_frame(&self) -> bool {
        self.panels
            .values()
            .any(|panel| panel.visible && panel.wants_next_frame)
    }

    /// Returns `true` if any registered panel has an unconsumed `commit_frame` waiting for GPU
    /// synchronization.
    #[must_use]
    pub fn has_pending_commits(&self) -> bool {
        self.panels
            .values()
            .any(|panel| panel.pending_commit.is_some())
    }

    /// Queues a `kylver_shell_panel_v1.frame_done(slot_idx, frame_seq)` acknowledgement to be
    /// emitted once the compositor presents the current frame (VBlank on DRM / submit on nested).
    pub fn queue_frame_done(&mut self, panel_id: PanelId, slot_idx: u32, frame_seq: u32) {
        self.pending_frame_dones
            .push((panel_id, slot_idx, frame_seq));
    }

    /// Returns `true` if any deferred `frame_done` acknowledgements are awaiting emission.
    #[must_use]
    pub fn has_pending_frame_dones(&self) -> bool {
        !self.pending_frame_dones.is_empty()
    }

    /// Emits all deferred `kylver_shell_panel_v1.frame_done` acknowledgements for still-alive
    /// panels and clears the queue.
    pub fn flush_frame_dones(&mut self) {
        for (panel_id, slot_idx, frame_seq) in std::mem::take(&mut self.pending_frame_dones) {
            if let Some(panel) = self.panels.get(&panel_id)
                && panel.resource.is_alive()
            {
                panel.resource.frame_done(slot_idx, frame_seq);
            }
        }
    }
}

pub(super) fn attach(
    state: &mut KylverState,
    (panel_id, resource): (PanelId, &KylverShellPanelV1),
    memfd: OwnedFd,
    byte_size: u32,
) {
    let byte_size_usize = usize::try_from(byte_size).unwrap_or(usize::MAX);
    let retained_fd = memfd.try_clone().ok();

    let reader = match ShmRingReader::from_fd(memfd, byte_size_usize) {
        Ok(reader) => reader,
        Err(err) => {
            warn!(
                panel = %panel_id,
                byte_size,
                error = %err,
                "rejected invalid memfd ring on kylver_shell_panel_v1.attach_ring"
            );
            return;
        }
    };
    let layout = *reader.layout();

    let Some(panel) = state.shell.panel_mut(panel_id) else {
        return;
    };
    panel.ring_layout = Some(layout);
    panel.ring_fd = retained_fd.map(|fd| (fd, byte_size_usize));
    panel.pending_ring = Some(reader);

    ack_superseded_and_pending(panel, resource);
    panel.freshness.discard_pending();
    state.needs_redraw = true;
    debug!(
        panel = %panel_id,
        byte_size,
        max_instances = layout.max_instances(),
        atlas_width = layout.atlas_width(),
        atlas_max_height = layout.atlas_max_height(),
        "attached validated memfd ring to shell panel"
    );
}

fn ack_superseded_and_pending(panel: &mut ShellPanelRecord, resource: &KylverShellPanelV1) {
    for old in panel.superseded_atlas_commits.drain(..) {
        if resource.is_alive() {
            resource.frame_done(old.slot_idx, old.frame_seq);
        }
    }
    if let Some(prev) = panel.pending_commit.take()
        && resource.is_alive()
    {
        resource.frame_done(prev.slot_idx, prev.frame_seq);
    }
}

fn apply_commit_state(
    panel: &mut ShellPanelRecord,
    meta: &FrameCommitMeta,
    headless_ack: bool,
) -> (bool, Option<DamageTarget>) {
    let blocked = panel.protection.blocked();
    let mut cleared_stale = false;
    if panel.ring_layout.is_some() {
        panel.protection.commit(headless_ack);
        cleared_stale = panel.freshness.mark_commit(headless_ack);
    }
    panel.last_glass = meta.glass;
    panel.wants_next_frame = meta.wants_next_frame;
    let target = panel
        .visible
        .then(|| DamageTarget::for_panel(panel))
        .flatten();
    let structure_changed =
        panel.visible && (cleared_stale || (blocked && !panel.protection.blocked()));
    (structure_changed, target)
}

pub(super) fn commit(
    state: &mut KylverState,
    panel_id: PanelId,
    resource: &KylverShellPanelV1,
    meta: FrameCommitMeta,
) {
    let frame_seq = meta.frame_seq;
    let headless_ack = !state.track_renderer_buffers;

    let Some(panel) = state.shell.panel_mut(panel_id) else {
        return;
    };
    if let Some(ref layout) = panel.ring_layout
        && let Err(err) = layout.validate_commit(&meta)
    {
        warn!(
            panel = %panel_id,
            frame_seq,
            error = %err,
            "rejected out-of-bounds commit_frame metadata"
        );
        return;
    }
    let (structure_changed, target) = apply_commit_state(panel, &meta, headless_ack);
    if headless_ack {
        ack_headless(panel, resource, meta);
    } else {
        queue_commit(panel, resource, meta);
    }
    if !headless_ack || structure_changed {
        state.needs_redraw = true;
    }
    if structure_changed {
        state.bump_structure();
    }
    mark_dirty(state, target);
}

fn ack_headless(
    panel: &mut ShellPanelRecord,
    resource: &KylverShellPanelV1,
    meta: FrameCommitMeta,
) {
    ack_superseded_and_pending(panel, resource);
    panel.last_frame_seq = Some(meta.frame_seq);
    resource.frame_done(meta.slot_idx, meta.frame_seq);
}

fn queue_commit(
    panel: &mut ShellPanelRecord,
    resource: &KylverShellPanelV1,
    meta: FrameCommitMeta,
) {
    let evicted = crate::rune_surface::coalesce_pending_commit(
        &mut panel.pending_commit,
        &mut panel.superseded_atlas_commits,
        meta,
        panel.ring_layout.is_some(),
    );
    if resource.is_alive() {
        for old in evicted {
            resource.frame_done(old.slot_idx, old.frame_seq);
        }
    }
}
