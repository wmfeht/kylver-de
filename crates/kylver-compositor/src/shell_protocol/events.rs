// SPDX-License-Identifier: MIT

//! Manager broadcasts and version-gated events.

use std::os::fd::{AsFd, BorrowedFd};

use kylver_protocol::{
    ipc::CaptureEventPayload,
    wayland::{
        command::seal_args,
        server::kylver_shell_manager_v1::{
            EVT_OBSERVE_PANEL_SINCE, EVT_REQUEST_PANEL_UPDATES_CONSENT_SINCE,
            EVT_SHELL_COMMAND_FD_SINCE, Event, KylverShellManagerV1, PanelRole,
        },
    },
};
use smithay::reexports::wayland_server::Resource;

#[cfg(debug_assertions)]
use crate::state::window_scene::WindowKind;

use super::{
    LaunchDesktopAppDispatch, ShellPanelRecord, ShellProtocolState,
    payloads::{
        send_hdr_state_snapshot, send_keybinds_snapshot, send_state_snapshot, send_theme_changed,
    },
};

const MAX_HDR_REVERT_ERROR_BYTES: usize = 1024;
const MAX_HDR_OUTPUT_NAME_BYTES: usize = 256;

pub(super) struct ShellCommand<'a> {
    pub seq: u32,
    pub target: &'a str,
    pub action: &'a str,
    pub args_json: &'a str,
}

impl ShellCommand<'_> {
    fn needs_fd(&self) -> Result<bool, &'static str> {
        // Reserve the header, sequence and three length-prefixed, padded strings.
        const WIRE_STRING_BUDGET: usize = 4096 - 36;
        let route_bytes = self.target.len() + self.action.len();
        if route_bytes > WIRE_STRING_BUDGET
            || self.target.contains('\0')
            || self.action.contains('\0')
        {
            return Err("invalid shell command target or action");
        }
        Ok(self.args_json.len() > 3072 || self.args_json.len() > WIRE_STRING_BUDGET - route_bytes)
    }
}

impl ShellProtocolState {
    fn panel_manager(&self, panel: &ShellPanelRecord, since: u32) -> Option<&KylverShellManagerV1> {
        let (client, manager) = self.sole_live_manager()?;
        if manager.version() < since
            || *client != panel.client_id
            || !panel.visible
            || panel.protection.blocked()
            || !panel.resource.is_alive()
            || !panel.surface.is_alive()
            || !manager.id().same_client_as(&panel.resource.id())
            || !manager.id().same_client_as(&panel.surface.id())
        {
            return None;
        }
        Some(manager)
    }

    pub(crate) fn panel_consent_manager(
        &self,
        panel: &ShellPanelRecord,
    ) -> Option<&KylverShellManagerV1> {
        self.panel_manager(panel, EVT_REQUEST_PANEL_UPDATES_CONSENT_SINCE)
            .filter(|_| panel.role == PanelRole::Bar)
    }

    pub fn request_panel_consent(
        &self,
        panel: &ShellPanelRecord,
        client: BorrowedFd<'_>,
        decision: BorrowedFd<'_>,
    ) -> bool {
        let Some(manager) = self.panel_consent_manager(panel) else {
            return false;
        };
        manager
            .send_event(Event::RequestPanelUpdatesConsent {
                wl_surface_id: panel.surface.id().protocol_id(),
                client,
                decision,
            })
            .is_ok()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn window_consent_manager(
        &self,
        panel: &ShellPanelRecord,
        kind: WindowKind,
    ) -> Option<&KylverShellManagerV1> {
        use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
            EVT_REQUEST_WINDOW_CONSENT_SINCE, EVT_REQUEST_XWAYLAND_WINDOW_CONSENT_SINCE,
        };

        let since = match kind {
            WindowKind::Native => EVT_REQUEST_WINDOW_CONSENT_SINCE,
            WindowKind::Xwayland => EVT_REQUEST_XWAYLAND_WINDOW_CONSENT_SINCE,
        };
        self.panel_manager(panel, since)
            .filter(|_| panel.role == PanelRole::Bar)
    }

    #[cfg(debug_assertions)]
    pub(crate) fn request_window_consent(
        &self,
        panel: &ShellPanelRecord,
        client: BorrowedFd<'_>,
        decision: BorrowedFd<'_>,
        kind: WindowKind,
        updates: bool,
    ) -> bool {
        use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
            EVT_REQUEST_WINDOW_UPDATES_CONSENT_SINCE,
            EVT_REQUEST_XWAYLAND_WINDOW_UPDATES_CONSENT_SINCE,
        };

        let Some(manager) = self.window_consent_manager(panel, kind) else {
            return false;
        };
        let wl_surface_id = panel.surface.id().protocol_id();
        let event = match (kind, updates) {
            (WindowKind::Native, false) => Event::RequestWindowConsent {
                wl_surface_id,
                client,
                decision,
            },
            (WindowKind::Native, true)
                if manager.version() >= EVT_REQUEST_WINDOW_UPDATES_CONSENT_SINCE =>
            {
                Event::RequestWindowUpdatesConsent {
                    wl_surface_id,
                    client,
                    decision,
                }
            }
            (WindowKind::Xwayland, false) => Event::RequestXwaylandWindowConsent {
                wl_surface_id,
                client,
                decision,
            },
            (WindowKind::Xwayland, true)
                if manager.version() >= EVT_REQUEST_XWAYLAND_WINDOW_UPDATES_CONSENT_SINCE =>
            {
                Event::RequestXwaylandWindowUpdatesConsent {
                    wl_surface_id,
                    client,
                    decision,
                }
            }
            _ => return false,
        };
        manager.send_event(event).is_ok()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn launcher_consent_manager(
        &self,
        bar: &ShellPanelRecord,
    ) -> Option<&KylverShellManagerV1> {
        use kylver_protocol::wayland::server::kylver_shell_manager_v1::EVT_REQUEST_LAUNCHER_CONSENT_SINCE;

        self.panel_manager(bar, EVT_REQUEST_LAUNCHER_CONSENT_SINCE)
            .filter(|_| bar.role == PanelRole::Bar)
    }

    #[cfg(debug_assertions)]
    pub(crate) fn request_launcher_consent(
        &self,
        bar: &ShellPanelRecord,
        client: BorrowedFd<'_>,
        decision: BorrowedFd<'_>,
    ) -> bool {
        let Some(manager) = self.launcher_consent_manager(bar) else {
            return false;
        };
        manager
            .send_event(Event::RequestLauncherConsent {
                wl_surface_id: bar.surface.id().protocol_id(),
                client,
                decision,
            })
            .is_ok()
    }

    pub fn request_panel_observation(
        &self,
        panel: &ShellPanelRecord,
        reply: BorrowedFd<'_>,
    ) -> bool {
        let Some(manager) = self.panel_manager(panel, EVT_OBSERVE_PANEL_SINCE) else {
            return false;
        };
        manager
            .send_event(Event::ObservePanel {
                wl_surface_id: panel.surface.id().protocol_id(),
                reply,
            })
            .is_ok()
    }

    /// Broadcasts `state_snapshot(json)` to all live shell managers if `json` differs from the
    /// previously pushed snapshot.
    pub fn broadcast_state_snapshot(&mut self, json: String) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        if self.managers.is_empty() {
            self.last_snapshot_json = None;
            return;
        }
        if self.last_snapshot_json.as_deref() == Some(json.as_str()) {
            return;
        }
        for (_, manager) in &self.managers {
            send_state_snapshot(manager, &json);
        }
        self.last_snapshot_json = Some(json);
    }

    pub fn broadcast_keybinds_snapshot(&mut self, layout: &str, json: String) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        if self.managers.is_empty() {
            self.last_keybinds_json = None;
            self.last_keybinds_layout = None;
            return;
        }
        if self.last_keybinds_json.as_deref() == Some(json.as_str())
            && self.last_keybinds_layout.as_deref() == Some(layout)
        {
            return;
        }
        for (_, manager) in &self.managers {
            send_keybinds_snapshot(manager, &json);
        }
        self.last_keybinds_json = Some(json);
        self.last_keybinds_layout = Some(layout.to_owned());
    }

    /// Broadcasts `theme_changed(toml_payload)` (or `theme_changed_fd` via `memfd` when large) to
    /// all live shell managers.
    pub fn broadcast_theme_changed(&mut self, toml_payload: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            send_theme_changed(manager, toml_payload);
        }
    }

    /// Sends `launcher_command(action, route)` to all live shell managers.
    pub fn send_launcher_command(&mut self, action: &str, route: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.launcher_command(action.to_owned(), route.to_owned());
        }
    }

    /// Sends `bar_command(action)` to all live shell managers.
    pub fn send_bar_command(&mut self, action: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.bar_command(action.to_owned());
        }
    }

    pub(super) fn broadcast_command(
        &mut self,
        command: ShellCommand<'_>,
    ) -> Result<(), &'static str> {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        if self.managers.is_empty() {
            return Err("kylver-shell is not connected");
        }
        let payload = if command.needs_fd()? {
            if self
                .managers
                .iter()
                .any(|(_, manager)| manager.version() < EVT_SHELL_COMMAND_FD_SINCE)
            {
                return Err("large shell commands require kylver-shell manager v11");
            }
            Some(
                seal_args(command.args_json)
                    .map_err(|_| "cannot seal large shell command payload")?,
            )
        } else {
            None
        };
        let ShellCommand {
            seq,
            target,
            action,
            args_json,
        } = command;
        for (_, manager) in &self.managers {
            if let Some((file, size)) = &payload {
                manager.shell_command_fd(
                    seq,
                    target.to_owned(),
                    action.to_owned(),
                    file.as_fd(),
                    *size,
                );
            } else {
                manager.shell_command(
                    seq,
                    target.to_owned(),
                    action.to_owned(),
                    args_json.to_owned(),
                );
            }
        }
        Ok(())
    }

    pub fn mark_atlas_resync_needed(&mut self) {
        self.atlas_resync_needed = true;
    }

    pub fn flush_pending_atlas_resync(&mut self) -> bool {
        if !self.atlas_resync_needed {
            return false;
        }
        self.send_gpu_reset();
        true
    }

    /// Sends `gpu_reset()` to all live shell managers after host GPU recovery.
    pub fn send_gpu_reset(&mut self) {
        self.atlas_resync_needed = false;
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.gpu_reset();
        }
    }

    /// Sends `capture_command(action, args_json)` to all live shell managers.
    pub fn send_capture_command(&mut self, action: &str, args_json: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.capture_command(action.to_owned(), args_json.to_owned());
        }
    }

    /// Sends `capture_event(event_json)` to all live shell managers.
    pub fn send_capture_event(&mut self, event: &CaptureEventPayload) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        if self.managers.is_empty() {
            return;
        }
        if let Ok(json) = serde_json::to_string(event) {
            for (_, manager) in &self.managers {
                manager.capture_event(json.clone());
            }
        }
    }

    /// Broadcasts `kylver_shell_manager_v1.dpms_changed(output_name, powered)` to all live shell
    /// managers bound at protocol version `>= 4`.
    pub fn broadcast_dpms_changed(&mut self, output_name: &str, powered: bool) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let powered_u32 = u32::from(powered);
        for (_, manager) in &self.managers {
            if manager.version() >= 4 {
                manager.dpms_changed(output_name.to_owned(), powered_u32);
            }
        }
    }

    /// Broadcasts `kylver_shell_manager_v1.lock_state_changed(locked, secure)` to all live shell
    /// managers bound at protocol version `>= 4`.
    pub fn broadcast_lock_state_changed(&mut self, locked: bool, secure: bool) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let locked_u32 = u32::from(locked);
        let secure_u32 = u32::from(secure);
        for (_, manager) in &self.managers {
            if manager.version() >= 4 {
                manager.lock_state_changed(locked_u32, secure_u32);
            }
        }
    }

    /// Sends `kylver_shell_manager_v1.launch_desktop_app(desktop_id, target_workspace)` to all
    /// live shell managers bound at protocol version `>= 6`. Returns `true` if delivered to at
    /// least one manager.
    pub fn send_launch_desktop_app(&mut self, desktop_id: &str, target_workspace: u32) -> bool {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let mut sent = false;
        for (_, manager) in &self.managers {
            if manager.version() >= 6 {
                manager.launch_desktop_app(desktop_id.to_owned(), target_workspace.max(1));
                sent = true;
            }
        }
        sent
    }

    pub fn send_launch_desktop_app_tracked(
        &mut self,
        request_id: u64,
        desktop_id: &str,
        target_workspace: u32,
    ) -> LaunchDesktopAppDispatch {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let ws = target_workspace.max(1);
        let (lo, hi) = kylver_protocol::wayland::pack_u64(request_id);
        if let Some((client_id, manager)) =
            self.managers.iter().find(|(_, mgr)| mgr.version() >= 19)
        {
            manager.launch_desktop_app_tracked(lo, hi, desktop_id.to_owned(), ws);
            return LaunchDesktopAppDispatch::Tracked(client_id.clone());
        }
        if self.send_launch_desktop_app(desktop_id, ws) {
            LaunchDesktopAppDispatch::Legacy
        } else {
            LaunchDesktopAppDispatch::Disconnected
        }
    }

    /// Broadcasts `kylver_shell_manager_v1.hdr_popover_command` to live v7+ shell managers.
    pub fn send_hdr_popover_command(
        &mut self,
        action: &str,
        target_window_id: Option<u64>,
        output_name: &str,
    ) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let (lo, hi) = kylver_protocol::wayland::pack_u64(target_window_id.unwrap_or(0));
        let safe_output = crate::hdr_store::truncate_utf8(output_name, MAX_HDR_OUTPUT_NAME_BYTES);
        for (_, manager) in &self.managers {
            if manager.version() >= 7 {
                manager.hdr_popover_command(action.to_owned(), lo, hi, safe_output.to_owned());
            }
        }
    }

    /// Broadcasts `hdr_state_snapshot` (or `hdr_state_snapshot_fd` above 3072 bytes) to live v7+
    /// shell managers.
    pub fn send_hdr_state_snapshot(&mut self, json: &str) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            send_hdr_state_snapshot(manager, json);
        }
    }

    /// Broadcasts `kylver_shell_manager_v1.hdr_revert_pending` (with `error_message` truncated
    /// UTF-8-safely to 1024 bytes) to live v7+ shell managers.
    pub fn send_hdr_revert_pending(
        &mut self,
        output_name: &str,
        remaining_secs: u8,
        error_message: &str,
    ) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        let safe_output = crate::hdr_store::truncate_utf8(output_name, MAX_HDR_OUTPUT_NAME_BYTES);
        let safe_error = crate::hdr_store::truncate_utf8(error_message, MAX_HDR_REVERT_ERROR_BYTES);
        for (_, manager) in &self.managers {
            if manager.version() >= 7 {
                manager.hdr_revert_pending(
                    safe_output.to_owned(),
                    u32::from(remaining_secs),
                    safe_error.to_owned(),
                );
            }
        }
    }
}
