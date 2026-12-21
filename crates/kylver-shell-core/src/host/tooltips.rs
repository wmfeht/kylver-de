// SPDX-License-Identifier: MIT

//! Bind the shared tooltip surface to its target output and update visibility.

use std::time::Instant;

use crate::overlay_host::{
    TOOLTIP_OFFSET_PX, TooltipCommand, TooltipRequest, compute_request_tooltip_rect,
    estimate_tooltip_size_with_style,
};
use crate::surface::{OutputInfo, TOOLTIP_SURFACE_ID};

use super::panels::guard_panel_call;
use super::transport::{HostTransport, PanelRequest};
use super::{HostRuntime, MountedPanel};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn is_tooltip_hover_alive(&self) -> bool {
        let Some(source_id) = self.tooltip_source_panel_id.as_deref() else {
            return false;
        };
        self.hovered_panel_id.as_deref() == Some(source_id)
            && self
                .panels
                .get(source_id)
                .is_some_and(|panel| panel.driver.is_visible())
    }

    pub(super) fn dismiss_tooltip_at(&mut self, now: Instant, preserve_warm: bool) {
        let cmd = self.tooltips.dismiss(now, preserve_warm);
        self.apply_tooltip_command(cmd);
    }

    fn rebind_tooltip_panel_output(
        &mut self,
        panel: &mut MountedPanel,
        target_gid: Option<u32>,
        target_output: Option<OutputInfo>,
    ) {
        let spec = panel.driver.spec().clone();
        match self.wayland.create_panel(PanelRequest {
            panel_id: TOOLTIP_SURFACE_ID.to_owned(),
            output_global_name: target_gid,
            role: spec.role,
            layer: spec.layer,
        }) {
            Ok(new_wayland) => {
                let _ = panel.driver.take_ring_reattach();
                new_wayland.attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
                let _ = guard_panel_call(TOOLTIP_SURFACE_ID, "on_gpu_reset", || {
                    panel.driver.on_gpu_reset();
                });
                let old_key = panel.wayland.surface_key();
                self.clear_held_repeat_for_surface(&old_key);
                self.wayland.unregister_surface(&old_key);
                let old_wayland = std::mem::replace(&mut panel.wayland, new_wayland);
                drop(old_wayland);
                panel.output_global_name = target_gid;
                panel.output = target_output;
                if let Some(out) = &panel.output {
                    panel.scale = out.scale;
                }
                panel.last_geometry = None;
                panel.last_exclusive_zone = None;
                panel.last_keyboard_mode = None;
                panel.last_visible = None;
                panel.last_blur_rect = None;
                panel.in_flight_seq = None;
            }
            Err(err) => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    target_output_global = ?target_gid,
                    error = %err,
                    "failed to rebind bar-tooltip panel to target wl_output"
                );
                if let Some(out) = target_output {
                    panel.scale = out.scale;
                    panel.output = Some(out);
                } else {
                    panel.output = None;
                }
            }
        }
    }

    pub(super) fn rebind_mounted_tooltip_unpinned(&mut self) {
        let Some(mut panel) = self.panels.remove(TOOLTIP_SURFACE_ID) else {
            return;
        };
        panel.driver.set_visible(false);
        self.rebind_tooltip_panel_output(&mut panel, None, None);
        panel.wayland.set_visible(false);
        panel.last_visible = Some(false);
        self.panels.insert(TOOLTIP_SURFACE_ID.to_owned(), panel);
    }

    pub(super) fn handle_hide_tooltip_at(&mut self, owner: Option<String>, now: Instant) {
        let cmd = match owner {
            Some(owner_id) => self.tooltips.hover_leave(&owner_id, now),
            None => self.tooltips.dismiss(now, false),
        };
        self.apply_tooltip_command(cmd);
    }

    pub(super) fn apply_tooltip_command(&mut self, cmd: TooltipCommand) {
        match cmd {
            TooltipCommand::Show(req) => self.show_tooltip(req),
            TooltipCommand::Hide => {
                self.tooltip_source_panel_id = None;
                self.set_panel_visibility(TOOLTIP_SURFACE_ID, false);
            }
            TooltipCommand::ScheduleTick(_) | TooltipCommand::Noop => {
                if self.tooltips.pending_or_visible_request().is_none() {
                    self.tooltip_source_panel_id = None;
                }
            }
        }
    }

    fn show_tooltip(&mut self, req: TooltipRequest) {
        let rect = self.tooltips.active_rect().unwrap_or_else(|| {
            let style = self.tooltips.tooltip_style();
            let est = estimate_tooltip_size_with_style(&req.text, &style);
            compute_request_tooltip_rect(&req, est, TOOLTIP_OFFSET_PX)
        });
        let target_output = req
            .monitor_global_id
            .and_then(|gid| self.outputs.get(&gid).cloned());
        let target_gid = target_output.as_ref().map(|o| o.global_name);
        if let Some(mut panel) = self.panels.remove(TOOLTIP_SURFACE_ID) {
            if target_gid.is_some() && panel.output_global_name != target_gid {
                self.rebind_tooltip_panel_output(&mut panel, target_gid, target_output);
            } else if let Some(out) = target_output {
                panel.scale = out.scale;
                panel.output = Some(out);
            }
            if !panel.driver.is_visible() {
                panel.in_flight_seq = None;
            }
            let next_size = (rect.width.max(1.0), rect.height.max(1.0));
            panel.logical_size = next_size;
            let _ = guard_panel_call(TOOLTIP_SURFACE_ID, "set_viewport", || {
                panel.driver.set_viewport(next_size, panel.scale);
            });
            panel.driver.set_visible(true);
            let ctx = self.build_context(&panel, true);
            let panicked = guard_panel_call(TOOLTIP_SURFACE_ID, "on_context", || {
                panel.driver.on_context(&ctx);
            })
            .is_none();
            self.sync_panel_properties(&mut panel, rect);
            self.panels.insert(TOOLTIP_SURFACE_ID.to_owned(), panel);
            if panicked {
                self.recover_from_panel_panic(TOOLTIP_SURFACE_ID);
            }
        }
    }
}
