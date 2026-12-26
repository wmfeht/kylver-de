// SPDX-License-Identifier: MIT

//! Adapter between the host loop and the compositor protocol.

use std::os::fd::BorrowedFd;

use kylver_protocol::shm_ring::FrameCommitMeta;
use kylver_services::IdleNotificationKind;
use wayland_client::backend::ObjectId;

use crate::surface::{BarEdge, DpmsMode, KeyboardMode, PanelBlurRect, PanelRole, SurfaceLayer};
use crate::wayland::{
    KeyRepeatInfo, WaylandClientError, WaylandEvent, WaylandPanelHandle, WaylandShellState,
};

pub(super) struct PanelRequest {
    pub(super) panel_id: String,
    pub(super) output_global_name: Option<u32>,
    pub(super) role: PanelRole,
    pub(super) layer: SurfaceLayer,
}

/// Internal transport-agnostic panel surface identifier.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum SurfaceKey {
    Wayland(ObjectId),
    #[cfg(test)]
    Mock(u64),
}

impl SurfaceKey {
    pub(super) fn protocol_id(&self) -> u32 {
        match self {
            Self::Wayland(id) => id.protocol_id(),
            #[cfg(test)]
            Self::Mock(id) => u32::try_from(*id).expect("mock surface"),
        }
    }
}

/// Internal abstraction over a per-panel protocol handle (`WaylandPanelHandle` in production,
/// mock recorder in isolated unit tests).
pub(super) trait PanelTransport {
    fn surface_key(&self) -> SurfaceKey;
    fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32);

    fn set_geometry(&self, geometry: (i32, i32, u32, u32));
    fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>);
    fn set_keyboard_interactivity(&self, mode: KeyboardMode);
    fn set_visible(&self, visible: bool);
    fn set_protected(&self, protected: bool) -> bool;
    fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>);
    fn set_blur_rect(&self, rect: PanelBlurRect);
    fn commit_frame(&self, meta: &FrameCommitMeta);
}

impl PanelTransport for WaylandPanelHandle {
    fn surface_key(&self) -> SurfaceKey {
        SurfaceKey::Wayland(self.surface_id())
    }

    fn attach_ring(&self, memfd: BorrowedFd<'_>, byte_size: u32) {
        WaylandPanelHandle::attach_ring(self, memfd, byte_size);
    }

    fn set_geometry(&self, (x, y, width, height): (i32, i32, u32, u32)) {
        WaylandPanelHandle::set_geometry(self, x, y, width, height);
    }

    fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>) {
        WaylandPanelHandle::set_exclusive_zone(self, zone);
    }

    fn set_keyboard_interactivity(&self, mode: KeyboardMode) {
        WaylandPanelHandle::set_keyboard_interactivity(self, mode);
    }

    fn set_protected(&self, protected: bool) -> bool {
        WaylandPanelHandle::set_protected(self, protected)
    }

    fn set_visible(&self, visible: bool) {
        WaylandPanelHandle::set_visible(self, visible);
    }

    fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>) {
        WaylandPanelHandle::set_input_region(self, rects);
    }

    fn set_blur_rect(&self, rect: PanelBlurRect) {
        let _ = WaylandPanelHandle::set_blur_rect(
            self,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rect.corner_radius_px,
        );
    }

    fn commit_frame(&self, meta: &FrameCommitMeta) {
        WaylandPanelHandle::commit_frame(self, meta);
    }
}

/// Internal abstraction over compositor protocol state (`WaylandShellState` in production,
/// mock transport in isolated unit tests).
pub(super) trait HostTransport {
    fn drain_events(&mut self) -> Vec<WaylandEvent>;
    fn panel_id_for_surface(&self, surface_key: &SurfaceKey) -> Option<&str>;
    fn unregister_surface(&mut self, surface_key: &SurfaceKey);
    fn repeat_info(&self) -> KeyRepeatInfo;
    fn create_panel(
        &mut self,

        request: PanelRequest,
    ) -> Result<Box<dyn PanelTransport>, WaylandClientError>;
    fn switch_workspace(&self, workspace_id: u32);
    fn switch_workspace_on_output(&self, output_name: &str, workspace_id: u32) {
        let _ = output_name;
        self.switch_workspace(workspace_id);
    }
    fn cycle_layout(&self);
    fn cycle_layout_on_output(&self, output_name: &str) {
        let _ = output_name;
        self.cycle_layout();
    }
    fn set_layout(&self, layout_id: &str);
    fn set_layout_on_output(&self, output_name: &str, layout_id: &str) {
        let _ = output_name;
        self.set_layout(layout_id);
    }
    fn focus_window(&self, window_id: u64);
    fn retry_resume_window(&self, window_id: u64) -> bool;
    fn close_window(&self, window_id: u64);
    fn toggle_float(&self, window_id: u64);
    fn reload_theme(&self);
    fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str);
    fn capture_request(&self, action: &str, args_json: &str);
    fn quit_session(&self) -> bool;
    fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool;
    fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool;
    fn request_lock(&self) -> bool;
    fn switch_keyboard_layout(&mut self, delta: i32) -> bool;
    fn set_keyboard_layout_index(&mut self, index: u32) -> bool;
    fn sync_activity_snapshot(&self, json_payload: &str) -> bool;
    fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool;
    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool;
    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind);
    fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool;
    fn set_window_hdr(&self, window_id: u64, patch_json: &str) -> bool;
    fn save_window_hdr(
        &self,
        window_id: u64,
        scope: &str,
        label: &str,
        output_scoped: bool,
    ) -> bool;
    fn reset_window_hdr(&self, window_id: u64, delete_saved: bool) -> bool;
    fn set_output_hdr(&self, output_name: &str, patch_json: &str) -> bool;
    fn set_output_hdr_enabled(&self, output_name: &str, enabled: bool) -> bool;
    fn confirm_output_hdr(&self, output_name: &str, keep: bool) -> bool;
    fn set_hdr_ab_compare(&self, window_id: u64, bypass: bool) -> bool;
    fn launch_desktop_app_result(&self, request_id: u64, ok: bool, error_message: &str) -> bool {
        let _ = (request_id, ok, error_message);
        false
    }
}

impl HostTransport for WaylandShellState {
    fn drain_events(&mut self) -> Vec<WaylandEvent> {
        WaylandShellState::drain_events(self)
    }

    fn panel_id_for_surface(&self, surface_key: &SurfaceKey) -> Option<&str> {
        match surface_key {
            SurfaceKey::Wayland(id) => WaylandShellState::panel_id_for_surface(self, id),
            #[cfg(test)]
            SurfaceKey::Mock(_) => None,
        }
    }

    fn unregister_surface(&mut self, surface_key: &SurfaceKey) {
        match surface_key {
            SurfaceKey::Wayland(id) => WaylandShellState::unregister_surface(self, id),
            #[cfg(test)]
            SurfaceKey::Mock(_) => {}
        }
    }

    fn repeat_info(&self) -> KeyRepeatInfo {
        WaylandShellState::repeat_info(self)
    }

    fn create_panel(
        &mut self,
        PanelRequest {
            panel_id,
            output_global_name,
            role,
            layer,
        }: PanelRequest,
    ) -> Result<Box<dyn PanelTransport>, WaylandClientError> {
        let handle =
            WaylandShellState::create_panel(self, panel_id, output_global_name, role, layer)?;
        Ok(Box::new(handle))
    }

    fn switch_workspace(&self, workspace_id: u32) {
        WaylandShellState::switch_workspace(self, workspace_id);
    }

    fn switch_workspace_on_output(&self, output_name: &str, workspace_id: u32) {
        WaylandShellState::switch_workspace_on_output(self, output_name, workspace_id);
    }

    fn cycle_layout(&self) {
        WaylandShellState::cycle_layout(self);
    }

    fn cycle_layout_on_output(&self, output_name: &str) {
        WaylandShellState::cycle_layout_on_output(self, output_name);
    }

    fn set_layout(&self, layout_id: &str) {
        WaylandShellState::set_layout(self, layout_id);
    }

    fn set_layout_on_output(&self, output_name: &str, layout_id: &str) {
        WaylandShellState::set_layout_on_output(self, output_name, layout_id);
    }

    fn focus_window(&self, window_id: u64) {
        WaylandShellState::focus_window(self, window_id);
    }

    fn retry_resume_window(&self, window_id: u64) -> bool {
        WaylandShellState::retry_resume_window(self, window_id)
    }

    fn close_window(&self, window_id: u64) {
        WaylandShellState::close_window(self, window_id);
    }

    fn toggle_float(&self, window_id: u64) {
        WaylandShellState::toggle_float(self, window_id);
    }

    fn reload_theme(&self) {
        WaylandShellState::reload_theme(self);
    }

    fn shell_reply(&self, seq: u32, ok: bool, json_payload: &str) {
        WaylandShellState::shell_reply(self, seq, ok, json_payload);
    }

    fn capture_request(&self, action: &str, args_json: &str) {
        WaylandShellState::capture_request(self, action, args_json);
    }

    fn quit_session(&self) -> bool {
        WaylandShellState::quit_session(self)
    }

    fn set_night_light(&self, enabled: bool, temperature_k: u32, mode: &str) -> bool {
        WaylandShellState::set_night_light(self, enabled, temperature_k, mode)
    }

    fn set_dpms(&self, mode: DpmsMode, output_name: Option<&str>) -> bool {
        WaylandShellState::set_dpms(self, mode, output_name)
    }

    fn request_lock(&self) -> bool {
        WaylandShellState::request_lock(self)
    }

    fn switch_keyboard_layout(&mut self, delta: i32) -> bool {
        WaylandShellState::switch_keyboard_layout(self, delta)
    }

    fn set_keyboard_layout_index(&mut self, index: u32) -> bool {
        WaylandShellState::set_keyboard_layout_index(self, index)
    }

    fn sync_activity_snapshot(&self, json_payload: &str) -> bool {
        WaylandShellState::sync_activity_snapshot(self, json_payload)
    }

    fn sync_app_catalog_fd(&self, memfd: BorrowedFd<'_>, byte_size: u32) -> bool {
        WaylandShellState::sync_app_catalog_fd(self, memfd, byte_size)
    }

    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        WaylandShellState::register_idle_timeout(self, kind, timeout_ms)
    }

    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        WaylandShellState::clear_idle_timeout(self, kind);
    }

    fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool {
        WaylandShellState::sync_text_input(self, enabled, secure, cursor_rect)
    }

    fn set_window_hdr(&self, window_id: u64, patch_json: &str) -> bool {
        WaylandShellState::set_window_hdr(self, window_id, patch_json)
    }

    fn save_window_hdr(
        &self,
        window_id: u64,
        scope: &str,
        label: &str,
        output_scoped: bool,
    ) -> bool {
        WaylandShellState::save_window_hdr(self, window_id, scope, label, output_scoped)
    }

    fn reset_window_hdr(&self, window_id: u64, delete_saved: bool) -> bool {
        WaylandShellState::reset_window_hdr(self, window_id, delete_saved)
    }

    fn set_output_hdr(&self, output_name: &str, patch_json: &str) -> bool {
        WaylandShellState::set_output_hdr(self, output_name, patch_json)
    }

    fn set_output_hdr_enabled(&self, output_name: &str, enabled: bool) -> bool {
        WaylandShellState::set_output_hdr_enabled(self, output_name, enabled)
    }

    fn confirm_output_hdr(&self, output_name: &str, keep: bool) -> bool {
        WaylandShellState::confirm_output_hdr(self, output_name, keep)
    }

    fn set_hdr_ab_compare(&self, window_id: u64, bypass: bool) -> bool {
        WaylandShellState::set_hdr_ab_compare(self, window_id, bypass)
    }

    fn launch_desktop_app_result(&self, request_id: u64, ok: bool, error_message: &str) -> bool {
        WaylandShellState::launch_desktop_app_result(self, request_id, ok, error_message)
    }
}
