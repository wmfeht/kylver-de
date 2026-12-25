// SPDX-License-Identifier: MIT

//! Multi-output lifecycle, reconfiguration, and panel/core output synchronization on
//! [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, OutputId, OutputInsets, Rect, Size};
use kylver_protocol::ipc::OutputSummary;
use smithay::{
    output::Output,
    utils::{Logical, Point},
};
use tracing::warn;

use crate::{output_management, output_registry::ManagedOutput};

use super::KylverState;

struct ReconfiguredOutputInfo {
    summary: OutputSummary,
    logical: Size,
    scale_120: u32,
    enabled: bool,
    is_independent: bool,
    name_changed: bool,
    hdr_changed: bool,
    unmirrored: Vec<OutputId>,
}

impl KylverState {
    /// Returns the primary display output, if any output is registered.
    #[must_use]
    pub fn primary_output(&self) -> Option<&ManagedOutput> {
        self.outputs.primary_output()
    }

    /// Returns the [`OutputSummary`] of the primary display output, if any output is registered.
    #[must_use]
    pub fn primary_output_info(&self) -> Option<&OutputSummary> {
        self.outputs.primary_output().map(|out| &out.info)
    }

    /// Returns the currently focused managed output (falling back to [`Self::primary_output`]).
    #[must_use]
    pub fn focused_output(&self) -> Option<&ManagedOutput> {
        self.outputs
            .get(self.core.focused_output())
            .filter(|out| out.is_independent())
            .or_else(|| self.outputs.primary_output())
    }

    /// Returns the independent enabled output whose global logical rectangle contains `pt`.
    #[must_use]
    pub fn output_at_point(&self, pt: Point<f64, Logical>) -> Option<&ManagedOutput> {
        self.outputs.output_at_point(pt)
    }

    /// Returns [`OutputSummary`] entries for all connected outputs sorted deterministically by
    /// `(x, y, name)` with live `focused` and `active_workspace` fields populated.
    #[must_use]
    pub fn ordered_output_summaries(&self) -> Vec<OutputSummary> {
        self.outputs
            .ordered_summaries(self.core.focused_output(), &self.core)
    }

    #[must_use]
    pub(super) fn output_center(rect: Rect) -> Point<f64, Logical> {
        (
            f64::from(rect.x) + f64::from(rect.width) * 0.5,
            f64::from(rect.y) + f64::from(rect.height) * 0.5,
        )
            .into()
    }

    #[must_use]
    fn pointer_is_untouched(&self) -> bool {
        self.auto_centered_pointer == Some(self.pointer_location)
    }

    /// Places the initial pointer at the logical center of `rect` and synchronizes Smithay's
    /// `PointerHandle` position, pointer focus, cursor output membership, and image-copy cursor
    /// metadata.
    pub(crate) fn place_initial_pointer_at_rect_center(&mut self, rect: Rect) {
        let center = Self::output_center(rect);
        self.pointer_location = center;
        self.auto_centered_pointer = Some(center);
        self.pointer.set_location(center);
        self.sync_pointer_output_focus(center);
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        self.sync_cursor_output_membership();
        self.sync_image_copy_cursors();
    }

    fn reposition_pointer_after_output_add(&mut self, id: OutputId, had_independent: bool) {
        let should_center = !had_independent && self.pointer_is_untouched();
        let initial_rect = if should_center {
            self.outputs
                .get(id)
                .filter(|out| out.is_independent())
                .map(|out| out.logical_rect)
        } else {
            None
        };
        if let Some(rect) = initial_rect {
            self.place_initial_pointer_at_rect_center(rect);
        } else {
            self.pointer_location = self.clamp_pointer(self.pointer_location);
        }
    }

    /// Registers a new output (e.g. DRM hotplug or headless virtual output), synchronizes it into
    /// [`Self::core`] via [`Action::OutputAdded`], and refreshes snapshots and surface membership.
    pub fn add_output(&mut self, info: OutputSummary) -> OutputId {
        self.add_output_inner(info, None)
    }

    pub fn add_output_with_identity(
        &mut self,
        info: OutputSummary,
        identity: kylver_tokens::MonitorIdentity,
    ) -> OutputId {
        self.add_output_inner(info, Some(identity))
    }

    fn add_output_inner(
        &mut self,
        info: OutputSummary,
        identity: Option<kylver_tokens::MonitorIdentity>,
    ) -> OutputId {
        let had_independent = self.outputs.iter().any(ManagedOutput::is_independent);
        let id = self.outputs.register_output(&self.display_handle, info);
        self.invalidate_broker_badge();
        if let Some(managed) = self.outputs.get(id) {
            let core_spec = managed.to_core_state(1, 1, OutputInsets::default());
            if let Some(ident) = identity {
                self.dispatch(Action::OutputAddedWithIdentity {
                    spec: core_spec,
                    identity: Box::new(ident),
                });
            } else {
                self.dispatch(Action::OutputAdded(core_spec));
            }
        }
        self.sync_output_management();
        self.sync_shell_exclusive_zone();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        if self.core.is_locked() {
            self.on_output_added_for_session_lock(id);
        }
        self.reposition_pointer_after_output_add(id, had_independent);
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        id
    }

    /// Removes output `id`, emits `wl_surface::leave` for surfaces on it, removes its `wl_output`
    /// global, migrates workspaces/windows in [`Self::core`], closes pinned shell panels, and
    /// re-anchors unpinned panels onto the newly focused output.
    pub fn remove_output(&mut self, id: OutputId) -> Option<ManagedOutput> {
        if let Some(managed) = self.outputs.get(id) {
            let wl_output = managed.wl_output.clone();
            self.leave_all_surfaces_on_output(id, &wl_output);
        }

        let (removed, unmirrored) = self.outputs.remove_output(&self.display_handle, id)?;
        self.invalidate_broker_badge();
        let _ = self.gamma_control.handle_output_removed(id);
        self.color_management.mark_output_inert(id);
        self.color_management.clear_output_primaries(id);
        let _ = self.hdr_store.remove_calibration_output(id);
        self.last_force_hdr_capable.remove(&id);
        self.prune_pending_confirmation_for(id, &removed.info.name);
        self.clear_output_vblank(id);
        self.image_capture.handle_output_removed(&removed.info.name);

        for other_id in unmirrored {
            self.sync_output_to_core(other_id);
        }
        self.dispatch(Action::OutputRemoved { id });

        let closed_panels = self.shell.close_panels_for_output(id);
        self.close_hdr_popover_if_pinned_to(id);
        let new_focused = self.core.focused_output();
        self.reanchor_unpinned_panels_to(new_focused);
        self.last_broadcast_dpms.remove(&removed.info.name);
        self.recompute_idle_inhibition(Instant::now());

        self.pointer_location = self.clamp_pointer(self.pointer_location);
        self.sync_output_management();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        self.sync_shell_exclusive_zone();
        if !closed_panels.is_empty() {
            self.sync_shell_keyboard_focus();
        }
        self.session_lock.handle_output_removed(id);
        if self.core.is_locked() {
            self.reconfigure_lock_surfaces_for_outputs();
        }
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        Some(removed)
    }

    fn apply_output_registry_update(
        &mut self,
        id: OutputId,
        info: OutputSummary,
        old_name: Option<&str>,
    ) -> Result<ReconfiguredOutputInfo, String> {
        let old_hdr_enabled = self.outputs.get(id).is_some_and(|out| out.info.hdr_enabled);
        let (managed, unmirrored) = self.outputs.update_output(&self.display_handle, id, info)?;
        let name_changed = old_name != Some(managed.info.name.as_str());
        let hdr_changed = old_hdr_enabled != managed.info.hdr_enabled;
        Ok(ReconfiguredOutputInfo {
            summary: managed.info.clone(),
            logical: managed.logical_size(),
            scale_120: managed.info.scale_120.max(60),
            enabled: managed.enabled,
            is_independent: managed.is_independent(),
            name_changed,
            hdr_changed,
            unmirrored,
        })
    }

    fn invalidate_capture_for_reconfigure(
        &mut self,
        reconf: &ReconfiguredOutputInfo,
        old_name: Option<&str>,
    ) {
        let invalidated = !reconf.is_independent || reconf.name_changed;
        if invalidated && let Some(prev_name) = old_name {
            self.image_capture.handle_output_removed(prev_name);
        }
    }

    fn clear_reconfigured_color_state(&mut self, id: OutputId, reconf: &ReconfiguredOutputInfo) {
        let topology_changed = !reconf.is_independent || reconf.name_changed;
        if topology_changed {
            self.color_management.mark_output_inert(id);
        }
        if topology_changed || reconf.hdr_changed {
            let _ = self.hdr_store.force_clear_calibration_patch(id);
        }
    }

    fn cleanup_reconfigured_output_state(
        &mut self,
        id: OutputId,
        reconf: &ReconfiguredOutputInfo,
        old_name: Option<&str>,
    ) {
        if !reconf.enabled {
            self.session_lock.handle_output_removed(id);
            self.prune_pending_confirmation_for(id, &reconf.summary.name);
        }
        if !reconf.is_independent {
            let _ = self.gamma_control.handle_output_disabled(id);
        }
        self.clear_reconfigured_color_state(id, reconf);
        self.invalidate_capture_for_reconfigure(reconf, old_name);
        let gamma_active = reconf.is_independent && self.gamma_control.has_active_lut(id);
        if let Some(managed) = self.outputs.get_mut(id) {
            managed.info.gamma_controlled = gamma_active;
        }
        if self.primary_output().is_some_and(|p| p.id == id) {
            self.last_output_refresh_mhz =
                i32::try_from(reconf.summary.refresh_mhz.max(1_000)).unwrap_or(60_000);
        }
    }

    fn configure_panels_on_independent_output(&mut self, output_id: OutputId) {
        let Some((logical, scale, name)) = self
            .outputs
            .get(output_id)
            .filter(|out| out.is_independent())
            .map(|out| {
                (
                    out.logical_size(),
                    out.info.scale_120.max(60),
                    out.info.name.clone(),
                )
            })
        else {
            return;
        };
        let include_unpinned = output_id == self.core.focused_output();
        self.shell.configure_panels_for_output(
            output_id,
            u32::try_from(logical.width.max(1)).unwrap_or(1),
            u32::try_from(logical.height.max(1)).unwrap_or(1),
            scale,
            &name,
            include_unpinned,
        );
    }

    fn sync_reconfigured_output_panels(&mut self, id: OutputId, reconf: &ReconfiguredOutputInfo) {
        self.sync_output_to_core(id);
        for &other_id in &reconf.unmirrored {
            self.sync_output_to_core(other_id);
            self.configure_panels_on_independent_output(other_id);
        }
        if !reconf.is_independent {
            let _ = self.shell.close_panels_for_output(id);
            self.close_hdr_popover_if_pinned_to(id);
            let new_focused = self.core.focused_output();
            self.reanchor_unpinned_panels_to(new_focused);
            self.sync_shell_keyboard_focus();
            return;
        }
        let include_unpinned = id == self.core.focused_output();
        self.shell.configure_panels_for_output(
            id,
            u32::try_from(reconf.logical.width.max(1)).unwrap_or(1),
            u32::try_from(reconf.logical.height.max(1)).unwrap_or(1),
            reconf.scale_120,
            &reconf.summary.name,
            include_unpinned,
        );
    }

    fn reposition_pointer_after_reconfigure(&mut self, id: OutputId, is_independent: bool) {
        let is_primary = self.primary_output().is_some_and(|p| p.id == id);
        let recenter = is_independent && self.pointer_is_untouched() && is_primary;
        let rect = recenter
            .then(|| self.outputs.get(id).map(|out| out.logical_rect))
            .flatten();
        if let Some(rect) = rect {
            let center = Self::output_center(rect);
            self.pointer_location = center;
            self.auto_centered_pointer = Some(center);
            self.pointer.set_location(center);
        } else {
            self.pointer_location = self.clamp_pointer(self.pointer_location);
        }
    }

    fn sync_post_reconfigure_subsystems(
        &mut self,
        id: OutputId,
        was_enabled: bool,
        reconf: &ReconfiguredOutputInfo,
    ) {
        self.sync_output_management();
        self.sync_all_window_output_memberships();
        self.sync_xwayland_scale();
        self.sync_x11_hidden_states();
        self.sync_shell_exclusive_zone();
        if self.core.is_locked() {
            if !was_enabled && reconf.enabled {
                self.on_output_added_for_session_lock(id);
            }
            self.reconfigure_lock_surfaces_for_outputs();
        }
        let time_ms = self.elapsed_ms();
        self.refresh_pointer_focus(time_ms);
        self.sync_cursor_output_membership();
        if reconf.is_independent && !self.core.is_locked() {
            self.image_capture.mark_output_dirty(&reconf.summary.name);
            self.sync_image_copy_constraints();
        }
        self.sync_image_copy_cursors();
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
    }

    /// Applies an updated [`OutputSummary`] to existing output `id`, updating its `wl_output`
    /// global, [`Self::core`] state, per-output shell panels, pointer clamp, and snapshots.
    ///
    /// # Errors
    /// Returns a validation error if `id` is unknown, `mirror_of` is invalid/cyclic, or disabling
    /// `id` would leave zero independent enabled outputs.
    pub fn reconfigure_output(
        &mut self,
        id: OutputId,
        info: OutputSummary,
    ) -> Result<OutputSummary, String> {
        let was_enabled = self.outputs.get(id).is_some_and(|out| out.enabled);
        let old_name = self.outputs.get(id).map(|out| out.info.name.clone());
        let will_retire_global = self.outputs.will_retire_global_on_update(id, &info)?;
        if will_retire_global
            && let Some(old_out) = self.outputs.get(id).map(|out| out.wl_output.clone())
        {
            self.leave_all_surfaces_on_output(id, &old_out);
        }

        let reconf = self.apply_output_registry_update(id, info, old_name.as_deref())?;
        self.invalidate_broker_badge();
        self.cleanup_reconfigured_output_state(id, &reconf, old_name.as_deref());
        self.sync_reconfigured_output_panels(id, &reconf);
        self.recompute_idle_inhibition(Instant::now());
        self.reposition_pointer_after_reconfigure(id, reconf.is_independent);
        self.sync_post_reconfigure_subsystems(id, was_enabled, &reconf);

        Ok(self
            .ordered_output_summaries()
            .into_iter()
            .find(|o| o.name == reconf.summary.name)
            .unwrap_or(reconf.summary))
    }

    /// Broadcasts any pending `OutputRegistry` topology/mode/scale/transform/enable changes to
    /// bound `zwlr_output_manager_v1` clients and bumps the monotonic configuration serial.
    pub fn sync_output_management(&mut self) {
        output_management::sync_outputs(self);
    }

    /// Updates primary output geometry and runs layout/panel synchronization.
    pub fn resize_output(&mut self, size: Size) {
        self.resize_output_with_refresh(size, 60_000);
    }

    /// Updates primary output geometry with an explicit refresh rate in millihertz (e.g. `120_000`
    /// for 120 Hz) and updates Wayland, shell panels, and [`Self::core`].
    pub fn resize_output_with_refresh(&mut self, size: Size, refresh_mhz: i32) {
        let clamped = Size::new(size.width.max(1), size.height.max(1));
        let refresh = refresh_mhz.max(1_000);
        self.last_output_refresh_mhz = refresh;
        let Some(primary_id) = self.primary_output().map(|o| o.id) else {
            self.dispatch(Action::OutputResized(clamped));
            return;
        };
        let Some(mut next) = self.outputs.get(primary_id).map(|o| o.info.clone()) else {
            return;
        };
        next.width = u32::try_from(clamped.width).unwrap_or(1);
        next.height = u32::try_from(clamped.height).unwrap_or(1);
        next.refresh_mhz = u32::try_from(refresh).unwrap_or(60_000);
        if let Err(err) = self.reconfigure_output(primary_id, next) {
            warn!(error = %err, "failed to resize primary output");
        }
    }

    /// Populates rich primary display metadata (connector name, EDID physical size, supported
    /// modes, fractional scale, and rotation) from the active backend (`drm` / `nested`).
    pub fn configure_primary_output(&mut self, mut info: OutputSummary) {
        info.enabled = true;
        if let Some(primary_id) = self.primary_output().map(|o| o.id) {
            if let Err(err) = self.reconfigure_output(primary_id, info) {
                warn!(error = %err, "failed to configure primary output");
            }
        } else {
            let _ = self.add_output(info);
        }
    }

    fn sync_output_to_core(&mut self, id: OutputId) {
        let Some(managed) = self.outputs.get(id) else {
            return;
        };
        let (active_ws, prev_ws, insets) =
            self.core
                .output(id)
                .map_or((1, 1, OutputInsets::default()), |existing| {
                    (
                        existing.active_workspace,
                        existing.prev_workspace,
                        existing.insets,
                    )
                });
        let core_spec = managed.to_core_state(active_ws, prev_ws, insets);
        self.dispatch(Action::OutputUpdated(core_spec));
    }

    pub(crate) fn reload_output_calibration_with_primaries(
        &mut self,
        output_id: OutputId,
        info: &OutputSummary,
    ) -> crate::hdr_store::CalibrationReloadResult {
        let serial = (!info.serial.trim().is_empty()).then_some(info.serial.as_str());
        let hdr_enabled = info.hdr_enabled
            || (self.simulated_nested_hdr
                && self.primary_output().is_none_or(|p| p.id == output_id));
        let result = self.hdr_store.reload_output_calibration_lut(
            output_id,
            (&info.name, serial),
            hdr_enabled,
        );
        if result.error.is_none() {
            self.color_management
                .set_output_measured_primaries(output_id, result.measured_primaries);
        }
        self.notify_color_management_output_changed(output_id);
        self.hdr_state_dirty_for_popover = true;
        self.needs_redraw = true;
        result
    }

    pub(crate) fn sync_output_calibration_edid(
        &mut self,
        output_id: OutputId,
        chrom: Option<crate::edid::EdidChromaticity>,
        dropped_hdr_to_sdr: bool,
    ) {
        self.color_management
            .set_output_edid_primaries(output_id, chrom);
        if dropped_hdr_to_sdr {
            let _ = self.hdr_store.force_clear_calibration_patch(output_id);
            self.set_output_hdr_active(output_id, false);
            if let Some(info) = self.outputs.get(output_id).map(|m| m.info.clone()) {
                let _ = self.reload_output_calibration_with_primaries(output_id, &info);
            }
        }
    }

    pub(crate) fn reanchor_unpinned_panels_to(&mut self, target_id: OutputId) {
        let Some((target_wl, width, height, scale_120, name)) = self
            .outputs
            .get(target_id)
            .filter(|out| out.is_independent())
            .or_else(|| self.primary_output())
            .map(|out| {
                let logical = out.logical_size();
                (
                    out.wl_output.clone(),
                    u32::try_from(logical.width.max(1)).unwrap_or(1),
                    u32::try_from(logical.height.max(1)).unwrap_or(1),
                    out.info.scale_120.max(60),
                    out.info.name.clone(),
                )
            })
        else {
            return;
        };
        let all_wl: Vec<Output> = self
            .outputs
            .iter()
            .map(|out| out.wl_output.clone())
            .collect();
        let all_refs: Vec<&Output> = all_wl.iter().collect();
        self.shell
            .reanchor_unpinned_panels(&target_wl, width, height, scale_120, &name, &all_refs);
        self.sync_panel_output_memberships();
    }
}
