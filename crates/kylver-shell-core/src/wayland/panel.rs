// SPDX-License-Identifier: MIT

//! Panel surface identity, ring submission, and resource teardown.

use std::os::fd::BorrowedFd;

use kylver_protocol::shm_ring::FrameCommitMeta;
use wayland_client::Proxy;
use wayland_client::backend::ObjectId;

use super::{WaylandPanelHandle, WaylandShellState};

impl WaylandPanelHandle {
    pub(crate) fn set_protected(&self, protected: bool) -> bool {
        if self.destroyed || !self.supports_protection || self.version() < 8 {
            return false;
        }
        self.panel.set_protected(u32::from(protected));
        true
    }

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

    /// Returns the negotiated `kylver_shell_panel_v1` protocol version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.panel.version()
    }

    /// Sets or clears a panel-local frosted-glass blur rectangle on `kylver_shell_panel_v1` v7+.
    ///
    /// Returns `true` when the request was sent, or `false` when destroyed or negotiated below v7.
    #[must_use]
    pub fn set_blur_rect(
        &self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        corner_radius_px: u32,
    ) -> bool {
        if self.destroyed {
            return false;
        }
        if self.panel.version() < 7 {
            tracing::debug!(
                panel_id = %self.panel_id,
                version = self.panel.version(),
                "kylver_shell_panel_v1 bound below v7; skipping set_blur_rect"
            );
            return false;
        }
        self.panel
            .set_blur_rect(x, y, width, height, corner_radius_px);
        true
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
