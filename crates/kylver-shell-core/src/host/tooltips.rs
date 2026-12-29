// SPDX-License-Identifier: MIT

use std::time::Instant;

use crate::overlay_host::{
    TOOLTIP_OFFSET_PX, TooltipCommand, TooltipRequest, compute_request_tooltip_rect,
    estimate_tooltip_size_with_style,
};
use crate::surface::TOOLTIP_SURFACE_ID;

use super::HostRuntime;
use super::panels::guard_panel_call;
use super::transport::HostTransport;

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

    pub(super) fn rebind_mounted_tooltip_unpinned(&mut self) {
        self.rebind_mounted_panel_unpinned(TOOLTIP_SURFACE_ID);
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
                let _ = self.rebind_panel_output(&mut panel, target_gid, target_output);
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
