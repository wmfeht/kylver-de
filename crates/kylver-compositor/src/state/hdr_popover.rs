// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_core::display_transaction::{HdrNoticePlacement, HdrPopoverTarget};
use kylver_core::{OutputId, WindowId};
use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};

use super::KylverState;

pub(crate) const HDR_POPOVER_PIN_OPEN_DEADLINE: Duration = Duration::from_millis(500);

impl KylverState {
    pub(crate) fn clear_active_hdr_popover_target(&mut self) {
        self.display.popover.dismissed();
    }

    pub(crate) fn absorb_stale_hdr_popover_hide(&mut self) -> bool {
        self.display.popover.absorb_stale_hide(Instant::now())
    }

    pub(crate) fn invalidate_hdr_popover(&mut self) {
        self.display.popover.invalidate();
    }

    pub(crate) fn on_hdr_popover_shown(&mut self) {
        self.display.popover.shown();
    }

    pub(super) fn detach_hdr_popover_window(&mut self, window: WindowId) {
        if self.display.popover.detach_window(window) {
            self.clear_hdr_ab_compare_and_notify();
        }
    }

    pub(crate) fn clear_hdr_ab_compare_and_notify(&mut self) {
        let cleared = self.hdr_store.clear_all_ab_compare();
        for wid in cleared {
            self.notify_window_hdr_changed(wid);
        }
    }

    pub(crate) fn queue_hdr_revert_error_if_missing(
        &mut self,
        output_name: &str,
        error_message: String,
    ) {
        let truncated = crate::hdr_store::truncate_utf8(&error_message, 1024);
        self.display.popover.report_error(output_name, truncated);
    }

    pub(crate) fn close_hdr_popover(&mut self) {
        self.clear_hdr_ab_compare_and_notify();
        self.display.popover.closed();
        let had_pin = self.shell.hdr_popover_panel_mut().is_some_and(|panel| {
            let cleared =
                panel.pinned_output_override.is_some() || panel.pinned_open_deadline.is_some();
            panel.pinned_output_override = None;
            panel.pinned_open_deadline = None;
            cleared
        });
        if had_pin {
            self.reanchor_unpinned_panels_to(self.core.focused_output());
        }
        self.shell.send_hdr_popover_command("close", None, "");
    }

    pub(crate) fn close_hdr_popover_if_active(&mut self) {
        let has_unclosed_panel = self.shell.hdr_popover_panel().is_some_and(|panel| {
            (panel.visible && !self.display.popover.is_closing())
                || panel.pinned_output_override.is_some()
                || panel.pinned_open_deadline.is_some()
        });
        let cleared_ab = self.hdr_store.clear_all_ab_compare();
        let had_ab = !cleared_ab.is_empty();
        for wid in cleared_ab {
            self.notify_window_hdr_changed(wid);
        }
        let popover = &self.display.popover;
        if has_unclosed_panel || popover.target().is_some() || popover.is_displaced() || had_ab {
            self.close_hdr_popover();
        }
    }

    pub(super) fn close_hdr_popover_if_pinned_to(&mut self, output_id: OutputId) {
        let pinned_here = self
            .shell
            .hdr_popover_panel()
            .is_some_and(|panel| panel.pinned_output_override == Some(output_id));
        let targeted_here = self
            .display
            .popover
            .target()
            .is_some_and(|target| target.output == output_id);
        if !pinned_here && !targeted_here {
            return;
        }
        self.clear_hdr_ab_compare_and_notify();
        if let Some(panel) = self.shell.hdr_popover_panel_mut() {
            panel.pinned_output_override = None;
            panel.pinned_open_deadline = None;
        }
        if self.display.popover.displace() {
            if self.shell.is_hdr_popover_visible() {
                self.display.popover.expect_stale_hide(Instant::now());
            }
            return;
        }
        self.display.popover.closed();
        self.shell.send_hdr_popover_command("close", None, "");
    }

    pub(crate) fn dispatch_hdr_popover_command(
        &mut self,
        action: &str,
        target_window: Option<WindowId>,
        target_output: Option<OutputId>,
    ) {
        match action {
            "close" | "hide" => {
                self.close_hdr_popover();
            }
            "open" | "toggle" => {
                self.open_or_toggle_hdr_popover(action, target_window, target_output)
            }
            _ => {}
        }
    }

    fn open_or_toggle_hdr_popover(
        &mut self,
        action: &str,
        target_window: Option<WindowId>,
        target_output: Option<OutputId>,
    ) {
        // Never suppress on generic `luau-modal` (Polkit/Portal vs non-security modals are
        // differentiated inside `kylver-shell-core`).
        if self.core.is_locked()
            || self.core.is_overview_active()
            || self.shell.is_capture_overlay_visible()
        {
            return;
        }
        if action == "toggle" && self.shell.is_hdr_popover_visible() {
            let out_name = self
                .display
                .popover
                .target()
                .and_then(|target| self.outputs.get(target.output))
                .map(|m| m.info.name.clone())
                .unwrap_or_default();
            self.clear_hdr_ab_compare_and_notify();
            self.shell
                .send_hdr_popover_command("toggle", target_window.map(|w| w.0), &out_name);
            return;
        }

        let valid_win = target_window.filter(|wid| self.windows.contains_key(wid));
        let Some((out_id, out_w, out_h, scale_120, out_name)) =
            self.resolve_hdr_popover_output(valid_win, target_output)
        else {
            return;
        };

        let target = HdrPopoverTarget {
            window: valid_win,
            output: out_id,
        };
        self.display
            .popover
            .opened(target, self.display.transaction.revision());
        if let Some(panel) = self.shell.hdr_popover_panel_mut() {
            panel.pinned_output_override = Some(out_id);
            panel.pinned_open_deadline = Some(Instant::now() + HDR_POPOVER_PIN_OPEN_DEADLINE);
            panel.output_name = Some(out_name.clone());
            panel.scale_120 = scale_120;
            // Emit `configure` strictly ahead of `hdr_popover_command` so the client lays out at
            // the pinned output's dimensions and scale before showing.
            if panel.resource.is_alive() {
                panel
                    .resource
                    .configure(out_w, out_h, scale_120, out_name.clone());
            }
        }
        self.sync_panel_output_memberships();
        self.shell
            .send_hdr_popover_command(action, valid_win.map(|w| w.0), &out_name);
        self.push_hdr_state_snapshot_for(valid_win, Some(&out_name));
    }

    fn resolve_hdr_popover_output(
        &self,
        target_window: Option<WindowId>,
        target_output: Option<OutputId>,
    ) -> Option<(OutputId, u32, u32, u32, String)> {
        let output = target_output
            .and_then(|oid| self.outputs.get(oid))
            .filter(|out| out.is_independent())
            .or_else(|| {
                target_window
                    .and_then(|wid| self.core.output_for_window(wid))
                    .and_then(|oid| self.outputs.get(oid))
                    .filter(|out| out.is_independent())
            })
            .or_else(|| self.focused_output())
            .or_else(|| self.primary_output())?;
        let logical = output.logical_size();
        Some((
            output.id,
            u32::try_from(logical.width.max(1)).unwrap_or(1),
            u32::try_from(logical.height.max(1)).unwrap_or(1),
            output.info.scale_120.max(60),
            output.info.name.clone(),
        ))
    }

    fn push_hdr_state_snapshot_for(
        &mut self,
        target_window: Option<WindowId>,
        output_name: Option<&str>,
    ) {
        let Some(snapshot) = self.build_hdr_popover_snapshot(target_window, output_name) else {
            return;
        };
        if let Ok(json) = serde_json::to_string(&snapshot) {
            self.shell.send_hdr_state_snapshot(&json);
        }
    }

    pub(super) fn flush_hdr_popover_runtime_events(&mut self) {
        for (output_name, remaining_secs, error_message) in self.drain_hdr_revert_events() {
            self.shell
                .send_hdr_revert_pending(&output_name, remaining_secs, &error_message);
        }
        for (action, window_id_opt, output_name) in self.drain_hdr_popover_commands() {
            let trimmed = output_name.trim();
            let output_id = (!trimmed.is_empty())
                .then(|| self.outputs.output_by_name(trimmed).map(|out| out.id))
                .flatten();
            self.dispatch_hdr_popover_command(&action, window_id_opt.map(WindowId), output_id);
        }
        self.present_display_notice();
        let revision = self.display.transaction.revision();
        if self.display.popover.needs_snapshot(revision) && self.shell.is_hdr_popover_visible() {
            self.display.popover.snapshot_published(revision);
            let (target_win, output_name) = match self.display.popover.target() {
                Some(target) => (
                    target.window,
                    self.outputs
                        .get(target.output)
                        .map(|out| out.info.name.clone()),
                ),
                None => (None, self.focused_output().map(|out| out.info.name.clone())),
            };
            self.push_hdr_state_snapshot_for(target_win, output_name.as_deref());
        }
    }

    // Deferred to the flush because DRM rolls back before it removes disconnected outputs.
    fn present_display_notice(&mut self) {
        if !self.display.popover.awaits_notice_placement() {
            return;
        }
        if !self.shell.is_connected() {
            self.abandon_display_notice();
            return;
        }
        self.observe_display_topology();
        let placement = self.display.popover.place_notice(
            &self.display.transaction,
            self.core.power(),
            self.core.focused_output(),
        );
        match placement {
            HdrNoticePlacement::Unchanged => {}
            HdrNoticePlacement::Close => self.close_hdr_popover(),
            HdrNoticePlacement::Open(output) => {
                self.open_or_toggle_hdr_popover("open", None, Some(output));
                if self.display.popover.target().is_none() {
                    self.abandon_display_notice();
                }
            }
        }
    }

    fn abandon_display_notice(&mut self) {
        self.display.popover.discard_notice();
        if self.display.popover.is_displaced() {
            self.close_hdr_popover();
        }
    }

    pub(super) fn dismiss_topmost_hdr_popover_if_outside(
        &mut self,
        hit_surface: Option<&WlSurface>,
    ) -> bool {
        let Some(hdr_surface) = self.shell.topmost_exclusive_hdr_popover_surface() else {
            return false;
        };
        if hit_surface.is_some_and(|surf| *surf == hdr_surface) {
            return false;
        }
        self.close_hdr_popover();
        true
    }
}
