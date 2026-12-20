//! Per-output hardware CRTC gamma control, Gamma <-> Night Light color policy arbitration, and
//! Night Light ramp/command synchronization on [`KylverState`].

use std::time::{Duration, Instant};

use kylver_core::OutputId;
use kylver_protocol::ipc::{NightLightCommand, NightLightSnapshot};

use crate::gamma_control::{OutputColorPlan, PendingGammaUpdate};

use super::KylverState;

fn should_push_night_light_snapshot(
    was_ramping: bool,
    still_ramping: bool,
    last_push: Option<Instant>,
    now: Instant,
) -> bool {
    const RAMP_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);
    if !still_ramping || !was_ramping {
        return true;
    }
    last_push.is_none_or(|prev| now.saturating_duration_since(prev) >= RAMP_SNAPSHOT_INTERVAL)
}

impl KylverState {
    /// Updates the advertised hardware CRTC gamma LUT size for output `id` (`0` marks gamma
    /// control unsupported on that output).
    ///
    /// If an active `zwlr_gamma_control_v1` client is revoked because `gamma_size` is unsupported
    /// or changed from the ramp size previously advertised to that client, clears
    /// `gamma_controlled`, refreshes shell snapshots, and marks a redraw.
    pub fn set_output_gamma_size(&mut self, id: OutputId, gamma_size: u32) {
        if self.gamma_control.set_output_gamma_size(id, gamma_size) {
            if let Some(managed) = self.outputs.get_mut(id) {
                managed.info.gamma_controlled = false;
            }
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
    }

    /// Records whether output `id` is currently running in binary HDR mode.
    ///
    /// Enabling HDR revokes any active `zwlr_gamma_control_v1` client (preserving hardware
    /// `gamma_size`), clears `gamma_controlled`, updates `hdr_active`, refreshes shell snapshots,
    /// and schedules a redraw.
    pub fn set_output_hdr_active(&mut self, id: OutputId, active: bool) {
        let revoked = self.gamma_control.set_output_hdr_active(id, active);
        let mut changed = revoked;
        if let Some(managed) = self.outputs.get_mut(id) {
            if managed.info.hdr_active != active {
                managed.info.hdr_active = active;
                changed = true;
            }
            if revoked && managed.info.gamma_controlled {
                managed.info.gamma_controlled = false;
                changed = true;
            }
        }
        if changed {
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
    }

    /// Drains all queued per-output [`PendingGammaUpdate`]s produced by `zwlr_gamma_control_v1`.
    #[must_use]
    pub fn take_pending_gamma_updates(
        &mut self,
    ) -> std::collections::BTreeMap<OutputId, PendingGammaUpdate> {
        self.gamma_control.take_pending_updates()
    }

    /// Drains the queued [`PendingGammaUpdate`] for a single output `id`, if any.
    #[must_use]
    pub fn take_pending_gamma_update_for(&mut self, id: OutputId) -> Option<PendingGammaUpdate> {
        self.gamma_control.take_pending_update_for(id)
    }

    /// Resolves the deterministic Gamma <-> Night Light [`OutputColorPlan`] for output `id` using
    /// live `zwlr_gamma_control_v1` ownership state and [`Self::color_arbiter`].
    #[must_use]
    pub fn resolve_output_color_policy(
        &self,
        id: OutputId,
        night_light_kelvin: u32,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        self.color_arbiter.resolve_with_hdr(
            id,
            self.gamma_control.has_active_lut(id),
            night_light_kelvin,
            hw_ctm_supported,
            self.gamma_control.is_output_hdr_active(id),
        )
    }

    /// Resolves the deterministic Gamma <-> Night Light [`OutputColorPlan`] for output `id` using
    /// the current live color temperature from [`Self::night_light`].
    #[must_use]
    pub fn resolve_output_color_policy_for_night_light(
        &self,
        id: OutputId,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        self.resolve_output_color_policy(id, self.night_light.effective_kelvin(), hw_ctm_supported)
    }

    /// Returns the connector names of all outputs currently yielded to an active
    /// `zwlr_gamma_control_v1` client LUT.
    #[must_use]
    pub fn night_light_yielded_outputs(&self) -> Vec<String> {
        self.outputs
            .iter()
            .filter(|managed| self.gamma_control.has_active_lut(managed.id))
            .map(|managed| managed.info.name.clone())
            .collect()
    }

    /// Builds a live [`NightLightSnapshot`] combining [`Self::night_light`] state with currently
    /// yielded `zwlr_gamma_control_v1` outputs.
    #[must_use]
    pub fn night_light_snapshot(&self) -> NightLightSnapshot {
        self.night_light
            .snapshot(self.night_light_yielded_outputs())
    }

    /// Executes a [`NightLightCommand`] (control IPC / `kylverctl`), refreshing shell snapshots
    /// and marking a redraw on any state change.
    ///
    /// # Errors
    /// Returns a human-readable validation error if command arguments are invalid.
    pub fn apply_night_light_command(
        &mut self,
        command: NightLightCommand,
    ) -> Result<NightLightSnapshot, String> {
        let mutated = self.night_light.apply_command(command)?;
        if mutated {
            self.push_shell_state_snapshot();
            self.last_night_light_snapshot_push = Some(Instant::now());
            self.needs_redraw = true;
        }
        Ok(self.night_light_snapshot())
    }

    /// Applies a `kylver_shell_manager_v1.set_night_light` update from `kylver-shell`, pushing an
    /// updated `CompositorSnapshot` and marking a redraw.
    pub fn apply_shell_night_light(&mut self, enabled: bool, temperature_k: u32, mode: &str) {
        self.night_light
            .apply_shell_set(enabled, temperature_k, mode);
        self.push_shell_state_snapshot();
        self.last_night_light_snapshot_push = Some(Instant::now());
        self.needs_redraw = true;
    }

    /// Advances the Night Light toggle ramp and adaptive schedule evaluator, marking a redraw
    /// whenever the effective color temperature or schedule state changes and pushing
    /// `CompositorSnapshot` updates on start, completion, and at most every `100 ms` during an
    /// active `1200 ms` toggle ramp.
    pub fn tick_night_light(&mut self) -> bool {
        let was_ramping = self.night_light.is_toggle_ramping();
        let changed = self.night_light.tick();
        if !changed {
            return false;
        }
        self.needs_redraw = true;
        let now = Instant::now();
        let still_ramping = self.night_light.is_toggle_ramping();
        if should_push_night_light_snapshot(
            was_ramping,
            still_ramping,
            self.last_night_light_snapshot_push,
            now,
        ) {
            self.push_shell_state_snapshot();
            self.last_night_light_snapshot_push = Some(now);
        }
        true
    }

    /// Returns the immediate live transient children whose `transient_parent_window` equals
    /// `parent_id` (snapshotted before removing `parent_id` on close/unmap).
    #[must_use]
    pub(crate) fn transient_children_of(
        &self,
        parent_id: kylver_core::WindowId,
    ) -> Vec<kylver_core::WindowId> {
        self.windows
            .keys()
            .copied()
            .filter(|&child_id| {
                child_id != parent_id && self.transient_parent_window(child_id) == Some(parent_id)
            })
            .collect()
    }

    /// Builds the acyclic transient lineage `[root, ..., parent, win_id]` bounded to
    /// [`crate::hdr_store::MAX_HDR_LINEAGE_DEPTH`] ancestor hops.
    #[must_use]
    pub(crate) fn hdr_lineage_chain(
        &self,
        win_id: kylver_core::WindowId,
    ) -> Vec<kylver_core::WindowId> {
        let mut chain = vec![win_id];
        let mut cursor = win_id;
        for _ in 0..crate::hdr_store::MAX_HDR_LINEAGE_DEPTH {
            let Some(parent) = self.transient_parent_window(cursor) else {
                break;
            };
            if chain.contains(&parent) {
                break;
            }
            chain.push(parent);
            cursor = parent;
        }
        chain.reverse();
        chain
    }

    /// Resolves the owning managed X11 window for an XWayland `override_redirect` popup/menu
    /// according to §4.2:
    /// - (a) `WM_TRANSIENT_FOR` -> `x11_to_window`
    /// - (b) PID match against focused X11 window, else visible X11 window intersecting or nearest
    ///   to `or_win`'s logical rect (matching PID first, then `WM_CLASS`)
    /// - (c) `None` (caller falls back to Output Default).
    #[expect(
        dead_code,
        reason = "consumed by WI-3A scene HDR pass when resolving XWayland override-redirect popup owners"
    )]
    #[must_use]
    pub(crate) fn resolve_override_redirect_parent_window(
        &self,
        or_win: &smithay::xwayland::X11Surface,
    ) -> Option<kylver_core::WindowId> {
        if let Some(parent_x11_id) = or_win.is_transient_for()
            && let Some(&parent_id) = self.x11_to_window.get(&parent_x11_id)
            && self.core.window(parent_id).is_some()
        {
            return Some(parent_id);
        }

        let or_pid = or_win.pid();
        let or_class = or_win.class();
        let or_rect = self.x11_surface_logical_rect(or_win);
        let focused = self.core.focused_window();

        if let Some(pid) = or_pid
            && let Some(fid) = focused
            && let Some(crate::xwayland::ManagedWindow::X11(fx)) = self.windows.get(&fid)
            && fx.pid() == Some(pid)
        {
            return Some(fid);
        }

        let mut best_pid: Option<(bool, i64, kylver_core::WindowId)> = None;
        let mut best_class: Option<(bool, i64, kylver_core::WindowId)> = None;
        let or_cx = (or_rect.x + or_rect.width * 0.5).round() as i64;
        let or_cy = (or_rect.y + or_rect.height * 0.5).round() as i64;

        for (&wid, managed) in &self.windows {
            let crate::xwayland::ManagedWindow::X11(x11) = managed else {
                continue;
            };
            let Some(win_state) = self.core.window(wid) else {
                continue;
            };
            if win_state.stashed || !self.core.is_workspace_visible(win_state.workspace) {
                continue;
            }
            let wrect = self.x11_surface_logical_rect(x11);
            let intersects = wrect.x < or_rect.x + or_rect.width
                && wrect.x + wrect.width > or_rect.x
                && wrect.y < or_rect.y + or_rect.height
                && wrect.y + wrect.height > or_rect.y;
            let w_cx = (wrect.x + wrect.width * 0.5).round() as i64;
            let w_cy = (wrect.y + wrect.height * 0.5).round() as i64;
            let dist_sq = (w_cx - or_cx)
                .saturating_pow(2)
                .saturating_add((w_cy - or_cy).saturating_pow(2));
            let key = (!intersects, dist_sq, wid);

            if or_pid.is_some() && x11.pid() == or_pid && best_pid.is_none_or(|b| key < b) {
                best_pid = Some(key);
            }
            if !or_class.is_empty()
                && x11.class().eq_ignore_ascii_case(&or_class)
                && best_class.is_none_or(|b| key < b)
            {
                best_class = Some(key);
            }
        }

        best_pid.or(best_class).map(|(_, _, wid)| wid)
    }

    /// Captures owned transient lineage metadata and effective output calibration for
    /// `(win_id, output_id)` so callers can invoke `&mut self.hdr_store` without borrow conflicts.
    #[must_use]
    pub(crate) fn build_hdr_lineage_for_output(
        &self,
        win_id: kylver_core::WindowId,
        output_id: OutputId,
    ) -> Option<OwnedHdrLineage> {
        let output = self.outputs.get(output_id)?;
        let serial = (!output.info.serial.trim().is_empty()).then_some(output.info.serial.as_str());
        let edid = crate::color_management::edid_calibration_from_summary(&output.info);
        let output_cfg = self
            .hdr_store
            .output_config_for(&output.info.name, serial)
            .cloned();
        let calibration = self
            .hdr_store
            .effective_calibration(&output.info.name, serial, edid);
        let chain = self.hdr_lineage_chain(win_id);
        let entries = chain
            .iter()
            .map(|&id| {
                let (app_id, title) = self
                    .windows
                    .get(&id)
                    .map(super::managed_window_metadata)
                    .unwrap_or_default();
                (id, app_id, title)
            })
            .collect();
        Some(OwnedHdrLineage {
            output_name: output.info.name.clone(),
            output_serial: output.info.serial.clone(),
            output_cfg,
            calibration,
            entries,
        })
    }

    /// Resolves effective HDR settings for `(win_id, output_id)` across its transient ancestor
    /// chain (including live session overrides and A/B compare bypass).
    #[must_use]
    pub fn resolve_window_hdr_on_output(
        &self,
        win_id: kylver_core::WindowId,
        output_id: OutputId,
    ) -> Option<crate::hdr_store::EffectiveWindowHdrResult> {
        let lineage = self.build_hdr_lineage_for_output(win_id, output_id)?;
        let nodes = lineage.nodes();
        self.hdr_store.resolve_effective_window_hdr(
            &nodes,
            lineage.output_cfg.as_ref(),
            lineage.calibration,
        )
    }

    /// Computes unified target-dominance `SaveScopeAvailability` for `(win_id, output_id)`.
    #[must_use]
    pub fn window_save_scope_availability(
        &self,
        win_id: kylver_core::WindowId,
        output_id: OutputId,
    ) -> kylver_tokens::hdr::SaveScopeAvailability {
        let Some(lineage) = self.build_hdr_lineage_for_output(win_id, output_id) else {
            return kylver_tokens::hdr::SaveScopeAvailability::default();
        };
        let nodes = lineage.nodes();
        self.hdr_store.save_scope_availability(
            &nodes,
            lineage.output_cfg.as_ref(),
            lineage.calibration,
        )
    }

    /// Extracts `(content_is_hdr, content_transfer, content_primaries, content_max_nits)` for
    /// window `win_id` from its committed `SurfaceColorDescription`.
    #[must_use]
    pub(crate) fn window_content_color_telemetry(
        &self,
        win_id: kylver_core::WindowId,
    ) -> (bool, String, String, Option<u32>) {
        let wl = self.windows.get(&win_id).and_then(|win| match win {
            crate::xwayland::ManagedWindow::Wayland(t) => Some(t.wl_surface().clone()),
            crate::xwayland::ManagedWindow::X11(x) => x.wl_surface(),
        });
        let Some(desc) = wl
            .as_ref()
            .and_then(crate::color_management::surface_color_description)
        else {
            return (false, "sRGB".to_owned(), "Rec.709".to_owned(), None);
        };
        (
            desc.is_hdr(),
            desc.transfer.label().to_owned(),
            desc.primaries.label().to_owned(),
            desc.declared_max_nits(),
        )
    }

    /// Unified descendant notification invoked on all window HDR mutations, dynamic reparenting,
    /// and parent removal: walks live transient descendants, marks redraw, updates color-management
    /// feedback & frog preferred metadata, and flags popover snapshot refresh.
    pub fn notify_window_hdr_changed(&mut self, root_win_id: kylver_core::WindowId) {
        let mut queue = std::collections::VecDeque::from([root_win_id]);
        let mut visited = std::collections::HashSet::new();
        let mut affected_surfaces = Vec::new();

        while let Some(wid) = queue.pop_front() {
            if !visited.insert(wid) {
                continue;
            }
            if let Some(managed) = self.windows.get(&wid) {
                match managed {
                    crate::xwayland::ManagedWindow::Wayland(t) => {
                        affected_surfaces.push(t.wl_surface().clone());
                    }
                    crate::xwayland::ManagedWindow::X11(x) => {
                        if let Some(wl) = x.wl_surface() {
                            affected_surfaces.push(wl);
                        }
                    }
                }
            }
            for child in self.transient_children_of(wid) {
                queue.push_back(child);
            }
        }

        for surface in &affected_surfaces {
            self.notify_surface_color_feedback_changed(surface);
            self.notify_frog_preferred_metadata(surface);
        }
        self.hdr_state_dirty_for_popover = true;
        self.needs_redraw = true;
    }

    /// Refreshes color feedback, popover state, and shell snapshot after global/output HDR changes.
    pub fn notify_all_hdr_state_changed(&mut self) {
        let output_ids: Vec<OutputId> = self.outputs.iter().map(|m| m.id).collect();
        for oid in output_ids {
            self.notify_color_management_output_changed(oid);
        }
        self.hdr_state_dirty_for_popover = true;
        self.needs_redraw = true;
        self.push_shell_state_snapshot();
    }
}

/// Owned transient lineage snapshot and effective output calibration used to invoke both
/// read-only and mutating [`crate::hdr_store::HdrConfigStore`] methods cleanly.
pub(crate) struct OwnedHdrLineage {
    pub(crate) output_name: String,
    pub(crate) output_serial: String,
    pub(crate) output_cfg: Option<kylver_tokens::hdr::OutputHdrConfig>,
    pub(crate) calibration: kylver_core::hdr::EffectiveOutputCalibration,
    entries: Vec<(kylver_core::WindowId, String, String)>,
}

impl OwnedHdrLineage {
    /// Borrows this lineage snapshot as [`crate::hdr_store::HdrLineageNode`] entries.
    #[must_use]
    pub(crate) fn nodes(&self) -> Vec<crate::hdr_store::HdrLineageNode<'_>> {
        self.entries
            .iter()
            .map(|(id, app_id, title)| crate::hdr_store::HdrLineageNode {
                window_id: *id,
                match_input: kylver_core::hdr::WindowMatchInput {
                    app_id,
                    title,
                    output_name: &self.output_name,
                    output_serial: &self.output_serial,
                },
            })
            .collect()
    }
}
