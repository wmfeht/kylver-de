// SPDX-License-Identifier: MIT

//! Panel surface identity, ring submission, and resource teardown.

use std::os::fd::BorrowedFd;

use kylver_protocol::shm_ring::FrameCommitMeta;
use wayland_client::backend::ObjectId;

use super::{WaylandPanelHandle, WaylandShellState};

impl WaylandPanelHandle {
    /// Attaches or replaces the double-buffered `memfd` ring for this panel.
    pub fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32) {
        self.panel.attach_ring(memfd, byte_size);
    }

    /// Commits a populated ring slot carrying Rune draw instances and dirty `R8` atlas rows.
    pub fn commit_frame(&self, meta: &FrameCommitMeta) {
        self.panel.commit_frame(
            meta.slot_idx,
            meta.frame_seq,
            meta.instance_count,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            meta.atlas_width,
            meta.atlas_height,
            meta.glass.blur_px,
            u32::from(meta.glass.opacity_u8),
            u32::from(meta.wants_next_frame),
        );
    }

    /// Destroys the `kylver_shell_panel_v1` and `wl_surface` objects cleanly.
    pub fn destroy(mut self) {
        self.destroy_inner();
    }

    fn destroy_inner(&mut self) {
        if !self.destroyed {
            self.destroyed = true;
            self.panel.destroy();
            self.surface.destroy();
        }
    }
}

impl Drop for WaylandPanelHandle {
    fn drop(&mut self) {
        self.destroy_inner();
    }
}

impl WaylandShellState {
    /// Resolves a Wayland `wl_surface` [`ObjectId`] to its registered `panel_id`, if any.
    #[must_use]
    pub fn panel_id_for_surface(&self, surface_id: &ObjectId) -> Option<&str> {
        self.surface_to_panel.get(surface_id).map(String::as_str)
    }

    /// Removes a surface-to-panel lookup mapping when a panel is destroyed.
    pub fn unregister_surface(&mut self, surface_id: &ObjectId) {
        self.surface_to_panel.remove(surface_id);
    }
}
