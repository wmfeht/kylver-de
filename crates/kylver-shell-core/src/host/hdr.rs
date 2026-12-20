// SPDX-License-Identifier: MIT

//! Live HDR popover lifecycle, mutual exclusion, blur/A-B cleanup, and v7 request dispatch.

use kylver_protocol::ipc::HdrPopoverStateSnapshot;

use crate::luau_host::{LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID};
use crate::surface::{CAPTURE_OVERLAY_SURFACE_ID, HDR_POPOVER_SURFACE_ID, ShellAction};

use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{HostRuntime, POLKIT_MODAL_EXTENSION_ID, PORTAL_PICKER_MODAL_EXTENSION_ID};

impl<T: HostTransport> HostRuntime<T> {
    fn is_security_modal_active(&self) -> bool {
        self.active_modal.is_active(POLKIT_MODAL_EXTENSION_ID)
            || self
                .active_modal
                .is_active(PORTAL_PICKER_MODAL_EXTENSION_ID)
    }

    fn is_hdr_popover_blocked(&self) -> bool {
        self.idle_daemon.lock_status().locked
            || self.latest_snapshot.compositor.raw().overview.is_some()
            || self
                .panels
                .get(CAPTURE_OVERLAY_SURFACE_ID)
                .is_some_and(|p| p.driver.is_visible())
            || self.is_security_modal_active()
    }

    pub(super) fn clear_hdr_ab_bypass(&mut self) {
        if let Some(window_id) = self.hdr_ab_bypass_window.take() {
            let _ = self.wayland.set_hdr_ab_compare(window_id, false);
        }
    }

    pub(super) fn dismiss_hdr_popover(&mut self) {
        self.clear_hdr_ab_bypass();
        if self
            .panels
            .get(HDR_POPOVER_SURFACE_ID)
            .is_some_and(|p| p.driver.is_visible())
        {
            self.set_panel_visibility(HDR_POPOVER_SURFACE_ID, false);
        }
    }

    fn reject_hdr_popover_open(&mut self) {
        self.clear_hdr_ab_bypass();
        let was_visible = self
            .panels
            .get(HDR_POPOVER_SURFACE_ID)
            .is_some_and(|p| p.driver.is_visible());
        if was_visible {
            self.set_panel_visibility(HDR_POPOVER_SURFACE_ID, false);
        }
        // Always emit set_visible(false) directly to bypass `panel.last_visible` deduplication so
        // the compositor clears `pinned_output_override` and `pinned_open_deadline` immediately.
        if let Some(panel) = self.panels.get(HDR_POPOVER_SURFACE_ID) {
            panel.wayland.set_visible(false);
        }
    }

    fn dismiss_overlays_for_hdr_popover(&mut self) {
        let launcher_id = self.launcher_panel_id.clone();
        if self
            .panels
            .get(&launcher_id)
            .is_some_and(|p| p.driver.is_visible())
        {
            self.handle_launcher_command("close", None);
        }
        if self
            .panels
            .get(LUAU_PANEL_SURFACE_ID)
            .is_some_and(|p| p.driver.is_visible())
        {
            self.dismiss_popout();
        }
        if !self.is_security_modal_active()
            && self
                .panels
                .get(LUAU_MODAL_SURFACE_ID)
                .is_some_and(|p| p.driver.is_visible())
        {
            self.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);
        }
    }

    pub(super) fn handle_hdr_popover_command(
        &mut self,
        action: &str,
        target_window_id: Option<u64>,
        output_name: &str,
    ) {
        match action {
            "close" | "hide" => self.dismiss_hdr_popover(),
            "open" | "toggle" => {
                if self.is_hdr_popover_blocked() {
                    self.reject_hdr_popover_open();
                    return;
                }
                let currently_visible = self
                    .panels
                    .get(HDR_POPOVER_SURFACE_ID)
                    .is_some_and(|p| p.driver.is_visible());
                if action == "toggle" && currently_visible {
                    self.dismiss_hdr_popover();
                    return;
                }
                if !self.panels.contains_key(HDR_POPOVER_SURFACE_ID) {
                    return;
                }
                self.dismiss_overlays_for_hdr_popover();
                let args = [
                    target_window_id.unwrap_or(0).to_string(),
                    output_name.to_owned(),
                ];
                if let Some(panel) = self.panels.get_mut(HDR_POPOVER_SURFACE_ID) {
                    let _ = guard_panel_call(HDR_POPOVER_SURFACE_ID, "on_command(open)", || {
                        let _ = panel.driver.on_command("open", &args, &self.dispatcher);
                    });
                }
                self.set_panel_visibility(HDR_POPOVER_SURFACE_ID, true);
            }
            other => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    action = other,
                    "ignoring unknown hdr_popover_command action"
                );
            }
        }
    }

    pub(super) fn handle_hdr_state_snapshot(&mut self, snapshot: HdrPopoverStateSnapshot) {
        self.hdr_ab_bypass_window = snapshot
            .ab_bypass
            .then_some(snapshot.target_window_id)
            .flatten();
        let Ok(json) = serde_json::to_string(&snapshot) else {
            return;
        };
        if let Some(panel) = self.panels.get_mut(HDR_POPOVER_SURFACE_ID) {
            let _ = guard_panel_call(HDR_POPOVER_SURFACE_ID, "on_command(snapshot)", || {
                let _ = panel
                    .driver
                    .on_command("snapshot", &[json], &self.dispatcher);
            });
        }
    }

    pub(super) fn handle_hdr_revert_pending(
        &mut self,
        output_name: &str,
        remaining_secs: u8,
        error_message: Option<&str>,
    ) {
        let args = [
            output_name.to_owned(),
            remaining_secs.to_string(),
            error_message.unwrap_or("").to_owned(),
        ];
        if let Some(panel) = self.panels.get_mut(HDR_POPOVER_SURFACE_ID) {
            let _ = guard_panel_call(HDR_POPOVER_SURFACE_ID, "on_command(revert-pending)", || {
                let _ = panel
                    .driver
                    .on_command("revert-pending", &args, &self.dispatcher);
            });
        }
    }

    pub(super) fn hdr_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::SetWindowHdr {
                window_id,
                patch_json,
            } => {
                let _ = self.wayland.set_window_hdr(window_id, &patch_json);
            }
            ShellAction::SaveWindowHdr {
                window_id,
                scope,
                label,
                output_scoped,
            } => {
                let _ = self
                    .wayland
                    .save_window_hdr(window_id, &scope, &label, output_scoped);
            }
            ShellAction::ResetWindowHdr {
                window_id,
                delete_saved,
            } => {
                let _ = self.wayland.reset_window_hdr(window_id, delete_saved);
            }
            ShellAction::SetOutputHdr {
                output_name,
                patch_json,
            } => {
                let _ = self.wayland.set_output_hdr(&output_name, &patch_json);
            }
            ShellAction::SetOutputHdrEnabled {
                output_name,
                enabled,
            } => {
                let _ = self.wayland.set_output_hdr_enabled(&output_name, enabled);
            }
            ShellAction::ConfirmOutputHdr { output_name, keep } => {
                let _ = self.wayland.confirm_output_hdr(&output_name, keep);
            }
            ShellAction::SetHdrAbCompare { window_id, bypass } => {
                if bypass {
                    self.hdr_ab_bypass_window = Some(window_id);
                } else if self.hdr_ab_bypass_window == Some(window_id) {
                    self.hdr_ab_bypass_window = None;
                }
                let _ = self.wayland.set_hdr_ab_compare(window_id, bypass);
            }
            _ => unreachable!("only HDR actions are routed here"),
        }
    }
}
