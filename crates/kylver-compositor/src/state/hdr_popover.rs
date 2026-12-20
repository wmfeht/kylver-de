// SPDX-License-Identifier: MIT

//! Transient multi-monitor pinning, A/B compare cleanup, v7 event flushing, and outside-dismiss
//! coordination for the live `hdr-popover` overlay on [`KylverState`].

use std::time::{Duration, Instant};

use kylver_core::{OutputId, WindowId};
use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};

use super::KylverState;

/// Grace period protecting an in-flight hidden transient output pin from premature
/// `reanchor_panels` expiry before `kylver-shell` responds with `set_visible(true)`.
pub(crate) const HDR_POPOVER_PIN_OPEN_DEADLINE: Duration = Duration::from_millis(500);

impl KylverState {
    pub(crate) fn clear_active_hdr_popover_target(&mut self) {
        self.active_hdr_popover_target = None;
    }

    /// Clears all active A/B compare bypasses and notifies every affected window lineage.
    pub(crate) fn clear_hdr_ab_compare_and_notify(&mut self) {
        let cleared = self.hdr_store.clear_all_ab_compare();
        for wid in cleared {
            self.notify_window_hdr_changed(wid);
        }
    }

    /// Queues an `hdr_revert_pending` error event unless the tail queued event already carries the
    /// same `(output_name, 0, error_message)` (preventing duplicate validator error broadcasts,
    /// including when `output_name` is empty or has surrounding whitespace).
    pub(crate) fn queue_hdr_revert_error_if_missing(
        &mut self,
        output_name: &str,
        error_message: String,
    ) {
        let trimmed = output_name.trim();
        let truncated = crate::hdr_store::truncate_utf8(&error_message, 1024);
        let duplicate = self
            .pending_hdr_revert_events
            .last()
            .is_some_and(|(out, secs, err)| {
                *secs == 0
                    && err == truncated
                    && if trimmed.is_empty() {
                        !out.is_empty()
                    } else {
                        out.trim() == trimmed
                    }
            });
        if !duplicate {
            self.queue_hdr_revert_event(trimmed.to_owned(), 0, error_message);
        }
    }

    /// Unconditionally clears A/B bypass and any transient `hdr-popover` pin, emitting
    /// `hdr_popover_command("close", 0, 0, "")` to live v7+ shell managers.
    pub(crate) fn close_hdr_popover(&mut self) {
        self.clear_hdr_ab_compare_and_notify();
        self.active_hdr_popover_target = None;
        self.hdr_popover_close_emitted = true;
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

    /// Closes `hdr-popover` and emits `"close"` only if popover state, a transient pin, or an A/B
    /// bypass is currently active (prevents duplicate `"close"` broadcasts between
    /// `clear_lock_transient_input_state` and `sync_lock_state_broadcast`).
    pub(crate) fn close_hdr_popover_if_active(&mut self) {
        let has_unclosed_panel = self.shell.hdr_popover_panel().is_some_and(|panel| {
            (panel.visible && !self.hdr_popover_close_emitted)
                || panel.pinned_output_override.is_some()
                || panel.pinned_open_deadline.is_some()
        });
        let cleared_ab = self.hdr_store.clear_all_ab_compare();
        let had_ab = !cleared_ab.is_empty();
        for wid in cleared_ab {
            self.notify_window_hdr_changed(wid);
        }
        if has_unclosed_panel || self.active_hdr_popover_target.is_some() || had_ab {
            self.close_hdr_popover();
        }
    }

    /// Closes `hdr-popover` and clears its transient pin when it is currently targeting or pinned
    /// to `output_id` (used on output unplug, disable, or mirror).
    pub(super) fn close_hdr_popover_if_pinned_to(&mut self, output_id: OutputId) {
        let pinned_here = self
            .shell
            .hdr_popover_panel()
            .is_some_and(|panel| panel.pinned_output_override == Some(output_id));
        let targeted_here = self
            .active_hdr_popover_target
            .is_some_and(|(_, oid)| oid == output_id);
        if !pinned_here && !targeted_here {
            return;
        }
        self.clear_hdr_ab_compare_and_notify();
        self.active_hdr_popover_target = None;
        self.hdr_popover_close_emitted = true;
        if let Some(panel) = self.shell.hdr_popover_panel_mut() {
            panel.pinned_output_override = None;
            panel.pinned_open_deadline = None;
        }
        self.shell.send_hdr_popover_command("close", None, "");
    }

    /// Resolves and dispatches an `hdr_popover_command` (`"open"`, `"toggle"`, `"close"`),
    /// enforcing compositor-side suppression, transient output pinning, and `configure` ordering
    /// ahead of `hdr_popover_command`.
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
                .active_hdr_popover_target
                .and_then(|(_, oid)| self.outputs.get(oid))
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

        self.active_hdr_popover_target = Some((valid_win, out_id));
        self.hdr_popover_close_emitted = false;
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
        self.hdr_state_dirty_for_popover = false;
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

    /// Flushes queued `hdr_revert_pending` events, `hdr_popover_command` events, and dirty
    /// `hdr_state_snapshot(_fd)` updates to live v7+ shell managers.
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
        if self.hdr_state_dirty_for_popover && self.shell.is_hdr_popover_visible() {
            self.hdr_state_dirty_for_popover = false;
            let (target_win, output_name) = match self.active_hdr_popover_target {
                Some((win, oid)) => (win, self.outputs.get(oid).map(|out| out.info.name.clone())),
                None => (None, self.focused_output().map(|out| out.info.name.clone())),
            };
            self.push_hdr_state_snapshot_for(target_win, output_name.as_deref());
        }
    }

    /// Handles direct-contact outside-dismiss strictly when `hdr-popover` is the topmost
    /// exclusive-keyboard shell panel. Returns `true` if `hdr-popover` was dismissed and the
    /// triggering press/touch/tip/button must be consumed.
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
