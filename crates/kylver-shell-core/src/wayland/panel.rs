// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;

use kylver_protocol::shm_ring::{DesktopCommitMeta, FrameCommitMeta};
use kylver_protocol::wayland::client::kylver_shell_panel_v1;
use wayland_client::Proxy;
use wayland_client::backend::ObjectId;

use super::{WaylandEvent, WaylandPanelHandle, WaylandShellState};

pub(super) fn translate_desktop_panel_event(
    panel_id: &str,
    surface_id: &ObjectId,
    event: kylver_shell_panel_v1::Event,
) -> Option<WaylandEvent> {
    match event {
        kylver_shell_panel_v1::Event::DesktopVisibility {
            output_name,
            generation,
            visible_mask_lo,
            visible_mask_hi,
            fully_occluded,
        } => Some(WaylandEvent::DesktopVisibility {
            panel_id: panel_id.to_owned(),
            surface_id: Some(surface_id.clone()),
            output_name,
            generation,
            visible_mask: u64::from(visible_mask_lo) | (u64::from(visible_mask_hi) << 32),
            fully_occluded: fully_occluded != 0,
        }),
        kylver_shell_panel_v1::Event::DesktopFrameSample {
            output_name,
            generation,
            now_ms,
            dt_ms,
        } => Some(WaylandEvent::DesktopFrameSample {
            panel_id: panel_id.to_owned(),
            surface_id: Some(surface_id.clone()),
            output_name,
            generation,
            now_ms,
            dt_ms,
        }),
        kylver_shell_panel_v1::Event::DesktopPresented {
            scene_seq,
            generation,
            completed_tracks_mask_lo,
            completed_tracks_mask_hi,
        } => Some(WaylandEvent::DesktopPresented {
            panel_id: panel_id.to_owned(),
            surface_id: Some(surface_id.clone()),
            scene_seq,
            generation,
            completed_tracks_mask: u64::from(completed_tracks_mask_lo)
                | (u64::from(completed_tracks_mask_hi) << 32),
        }),
        kylver_shell_panel_v1::Event::DesktopRejected {
            scene_seq,
            generation,
            record_index,
            reason,
        } => Some(WaylandEvent::DesktopRejected {
            panel_id: panel_id.to_owned(),
            surface_id: Some(surface_id.clone()),
            scene_seq,
            generation,
            record_index,
            reason,
        }),
        _ => None,
    }
}

impl WaylandPanelHandle {
    pub fn commit_desktop_frame(&self, meta: &DesktopCommitMeta) -> bool {
        if self.destroyed || self.version() < 9 {
            return false;
        }
        self.panel.commit_desktop_scene(
            meta.slot_idx,
            meta.frame_seq,
            meta.scene_seq,
            meta.generation,
            meta.resource_epoch,
            meta.payload_offset,
            meta.payload_bytes,
            meta.instance_count,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            meta.atlas_width,
            meta.atlas_height,
        );
        true
    }

    pub fn set_desktop_frame_subscription(&self, enabled: bool, max_hz: u32) -> bool {
        if self.destroyed || self.version() < 9 {
            return false;
        }
        self.panel
            .set_desktop_frame_subscription(u32::from(enabled), max_hz);
        true
    }

    pub(crate) fn set_protected(&self, protected: bool) -> bool {
        if self.destroyed || !self.supports_protection || self.version() < 8 {
            return false;
        }
        self.panel.set_protected(u32::from(protected));
        true
    }

    pub fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32) {
        self.panel.attach_ring(memfd, byte_size);
    }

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

    #[must_use]
    pub fn version(&self) -> u32 {
        self.panel.version()
    }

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
    #[must_use]
    pub const fn desktop_capabilities(
        &self,
    ) -> Option<kylver_protocol::desktop_widgets::DesktopCapabilities> {
        self.desktop_capabilities
    }

    #[must_use]
    pub const fn supports_desktop_plane(&self) -> bool {
        self.manager_version >= 22 && self.desktop_capabilities.is_some()
    }

    #[must_use]
    pub fn panel_id_for_surface(&self, surface_id: &ObjectId) -> Option<&str> {
        self.surface_to_panel.get(surface_id).map(String::as_str)
    }

    pub fn unregister_surface(&mut self, surface_id: &ObjectId) {
        self.surface_to_panel.remove(surface_id);
    }
}
