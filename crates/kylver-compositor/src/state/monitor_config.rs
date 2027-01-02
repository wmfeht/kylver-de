// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::OutputId;
use kylver_core::display_transaction::{
    DisplayAction, DisplayEdit, DisplayRejection, HdrPersistence, HdrPopoverRequest, HdrPopoverVerb,
};
use kylver_protocol::ipc::{HdrPopoverStateSnapshot, HdrRevertPendingSnapshot, OutputSummary};
use kylver_tokens::hdr::builtin_hdr_presets;
use tracing::warn;

use crate::{
    color_management::edid_calibration_from_summary,
    monitors::{
        PendingOutputChange, TearingPolicy, VrrMode, logical_output_size,
        reflow::{LogicalOutputRect, resolve_reflow_positions},
    },
};

use super::KylverState;
use super::display_transaction::{pending_change_from_summary, topology_from_summary};

pub type HdrCapabilityResolver = Box<dyn Fn(OutputId, &OutputSummary, bool) -> bool>;

pub(super) struct MonitorModeUpdate {
    pub(super) width: Option<u32>,
    pub(super) height: Option<u32>,
    pub(super) refresh_mhz: Option<u32>,
    pub(super) scale_120: Option<u32>,
    pub(super) transform: Option<u8>,
    pub(super) x: Option<i32>,
    pub(super) y: Option<i32>,
}

pub(super) struct MonitorPolicyUpdate {
    pub(super) mirror_of: Option<String>,
    pub(super) enabled: Option<bool>,
    pub(super) vrr: Option<VrrMode>,
    pub(super) tearing: Option<TearingPolicy>,
    pub(super) hdr: Option<bool>,
}

impl MonitorPolicyUpdate {
    pub(super) fn edit(
        &self,
        output: OutputId,
        confirm: bool,
        suppress_prompt: bool,
    ) -> DisplayEdit {
        DisplayEdit {
            output,
            hdr: self.hdr,
            confirm,
            suppress_prompt,
        }
    }
}

impl KylverState {
    fn validate_positive_i32_dimension(label: &str, value: u32) -> Result<u32, String> {
        if value == 0 || i32::try_from(value).is_err() {
            return Err(format!(
                "monitor {label} must be in 1..={}, got {value}",
                i32::MAX
            ));
        }
        Ok(value)
    }

    fn validate_scale_120(s120: u32) -> Result<u32, String> {
        if !(60..=480).contains(&s120) {
            return Err(format!(
                "monitor scale_120 must be in 60..=480 (0.5x..=4.0x), got {s120}"
            ));
        }
        Ok(s120)
    }

    fn validate_transform(transform: u8) -> Result<u8, String> {
        if transform > 3 {
            return Err(format!("monitor transform must be 0..=3, got {transform}"));
        }
        Ok(transform)
    }

    fn validate_refresh_mhz(hz: u32) -> Result<u32, String> {
        if hz < 1_000 || i32::try_from(hz).is_err() {
            return Err(format!(
                "monitor refresh_mhz must be in 1000..={}, got {hz}",
                i32::MAX
            ));
        }
        Ok(hz)
    }

    fn apply_monitor_refresh(
        next: &mut OutputSummary,
        update: &MonitorModeUpdate,
    ) -> Result<(), String> {
        if let Some(hz) = update.refresh_mhz {
            next.refresh_mhz = Self::validate_refresh_mhz(hz)?;
            return Ok(());
        }
        if update.width.is_none() && update.height.is_none() {
            return Ok(());
        }
        if let Some(best) = next
            .available_modes
            .iter()
            .filter(|m| m.width == next.width && m.height == next.height)
            .max_by_key(|m| m.refresh_mhz)
        {
            next.refresh_mhz = best.refresh_mhz;
        }
        Ok(())
    }

    pub(super) fn apply_monitor_mode_fields(
        next: &mut OutputSummary,
        update: &MonitorModeUpdate,
    ) -> Result<(), String> {
        if let Some(w) = update.width {
            next.width = Self::validate_positive_i32_dimension("width", w)?;
        }
        if let Some(h) = update.height {
            next.height = Self::validate_positive_i32_dimension("height", h)?;
        }
        Self::apply_monitor_refresh(next, update)?;
        if let Some(s120) = update.scale_120 {
            next.scale_120 = Self::validate_scale_120(s120)?;
        }
        if let Some(t) = update.transform {
            next.transform = Self::validate_transform(t)?;
        }
        if let Some(nx) = update.x {
            next.x = nx;
        }
        if let Some(ny) = update.y {
            next.y = ny;
        }
        Ok(())
    }

    fn apply_monitor_mirror(
        next: &mut OutputSummary,
        mirror_of: Option<String>,
    ) -> Result<(), String> {
        let Some(mirror) = mirror_of else {
            return Ok(());
        };
        let trimmed = mirror.trim();
        if trimmed.is_empty() {
            next.mirror_of = None;
        } else if trimmed.eq_ignore_ascii_case(next.name.trim()) {
            return Err(format!("monitor `{}` cannot mirror itself", next.name));
        } else {
            next.mirror_of = Some(trimmed.to_owned());
        }
        Ok(())
    }

    pub(super) fn resolve_monitor_set_target(&self, name: &str) -> Result<OutputId, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return self
                .focused_output()
                .or_else(|| self.primary_output())
                .map(|out| out.id)
                .ok_or_else(|| "no connected monitors".to_owned());
        }
        self.outputs
            .output_by_name(trimmed)
            .map(|out| out.id)
            .ok_or_else(|| {
                format!(
                    "unknown monitor `{trimmed}` (connected: {})",
                    self.outputs.connected_names().join(", ")
                )
            })
    }

    pub(super) fn apply_monitor_policy_fields(
        &self,
        next: &mut OutputSummary,
        policy: &MonitorPolicyUpdate,
    ) -> Result<(), String> {
        Self::apply_monitor_mirror(next, policy.mirror_of.clone())?;
        if let Some(en) = policy.enabled {
            next.enabled = en;
        }
        if let Some(vrr_mode) = policy.vrr {
            next.vrr = vrr_mode;
            if vrr_mode == VrrMode::Off || !next.vrr_capable {
                next.vrr_active = false;
            }
        }
        if let Some(hdr_req) = policy.hdr {
            if hdr_req && !next.enabled {
                return Err(format!(
                    "cannot enable HDR on disabled monitor `{}`; pass --enable or enable the output first",
                    next.name
                ));
            }
            if hdr_req && !next.hdr_capable {
                return Err(format!(
                    "monitor `{}` does not report HDR capability (EDID/KMS); enable `force_hdr_capable` / 'Allow unverified HDR' to override",
                    next.name
                ));
            }
            next.hdr_enabled = hdr_req;
            if !hdr_req {
                next.hdr_active = false;
            }
        }
        if !next.enabled {
            next.vrr_active = false;
            next.hdr_enabled = false;
            next.hdr_active = false;
        }
        if let Some(tearing_policy) = policy.tearing {
            next.tearing = tearing_policy;
        } else if next.tearing == TearingPolicy::Off {
            let serial = (!next.serial.trim().is_empty()).then_some(next.serial.as_str());
            next.tearing = self
                .monitor_store
                .get_for_output(&next.name, serial)
                .map_or(TearingPolicy::Off, |cfg| cfg.tearing);
        }
        Ok(())
    }

    fn run_output_config_validator(&self, candidate: &OutputSummary) -> Result<(), String> {
        let change = pending_change_from_summary(candidate);
        self.output_management.validate_changes(&[change])
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "preserves existing 12-argument public signature while delegating to apply_monitor_set_with_hdr"
    )]
    pub fn apply_monitor_set(
        &mut self,
        name: &str,
        width: Option<u32>,
        height: Option<u32>,
        refresh_mhz: Option<u32>,
        scale_120: Option<u32>,
        transform: Option<u8>,
        x: Option<i32>,
        y: Option<i32>,
        mirror_of: Option<String>,
        enabled: Option<bool>,
        vrr: Option<VrrMode>,
        tearing: Option<TearingPolicy>,
    ) -> Result<OutputSummary, String> {
        self.apply_monitor_set_with_hdr(
            name,
            width,
            height,
            refresh_mhz,
            scale_120,
            transform,
            x,
            y,
            mirror_of,
            enabled,
            vrr,
            tearing,
            None,
            false,
            false,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "maps MonitorCommand::Set fields directly without intermediate wrapper boilerplate"
    )]
    pub fn apply_monitor_set_with_hdr(
        &mut self,
        name: &str,
        width: Option<u32>,
        height: Option<u32>,
        refresh_mhz: Option<u32>,
        scale_120: Option<u32>,
        transform: Option<u8>,
        x: Option<i32>,
        y: Option<i32>,
        mirror_of: Option<String>,
        enabled: Option<bool>,
        vrr: Option<VrrMode>,
        tearing: Option<TearingPolicy>,
        hdr: Option<bool>,
        confirm: bool,
        suppress_confirm_popover: bool,
    ) -> Result<OutputSummary, String> {
        self.observe_display_topology();
        let target_id = self.resolve_monitor_set_target(name)?;
        let prev = self
            .outputs
            .get(target_id)
            .map(|out| out.info.clone())
            .ok_or_else(|| format!("unknown monitor `{}`", name.trim()))?;
        let mut next = prev.clone();

        let mode_update = MonitorModeUpdate {
            width,
            height,
            refresh_mhz,
            scale_120,
            transform,
            x,
            y,
        };
        Self::apply_monitor_mode_fields(&mut next, &mode_update)?;

        let policy_update = MonitorPolicyUpdate {
            mirror_of,
            enabled,
            vrr,
            tearing,
            hdr,
        };
        self.apply_monitor_policy_fields(&mut next, &policy_update)?;

        let old_rect =
            (prev.enabled && next.enabled && prev.mirror_of.is_none() && next.mirror_of.is_none())
                .then(|| logical_rect(&prev));

        // Run synchronous backend atomic validator strictly before mutating OutputRegistry.
        if let Err(err) = self.run_output_config_validator(&next) {
            if policy_update.hdr == Some(true) {
                self.queue_hdr_revert_error(&next.name, &err);
            }
            return Err(err);
        }

        let reflow_from = old_rect.filter(|_| x.is_none() && y.is_none());
        let mut edits = vec![policy_update.edit(target_id, confirm, suppress_confirm_popover)];
        let updated = self.with_display_batch(|state| {
            let updated = state.reconfigure_output(target_id, next)?;
            if let Some(old_rect) = reflow_from {
                edits.extend(state.reflow_neighbours(target_id, old_rect, &updated));
            }
            Ok::<_, String>(updated)
        })?;
        self.submit_display_edits(edits);
        Ok(updated)
    }

    fn reflow_neighbours(
        &mut self,
        target_id: OutputId,
        old_rect: LogicalOutputRect,
        updated: &OutputSummary,
    ) -> Vec<DisplayEdit> {
        let new_size = logical_rect(updated).size;
        let neighbours: Vec<(OutputId, OutputSummary, LogicalOutputRect)> = self
            .outputs
            .iter()
            .filter(|out| out.id != target_id && out.info.enabled && out.info.mirror_of.is_none())
            .map(|out| (out.id, out.info.clone(), logical_rect(&out.info)))
            .collect();
        let rects: Vec<LogicalOutputRect> = neighbours.iter().map(|(_, _, r)| *r).collect();
        let positions = resolve_reflow_positions(old_rect, new_size, &rects);
        let moves: Vec<(OutputId, OutputSummary)> = neighbours
            .into_iter()
            .zip(positions)
            .filter_map(|((id, mut info, _), next_pos)| {
                let (x, y) = next_pos?;
                info.x = x;
                info.y = y;
                Some((id, info))
            })
            .collect();
        let mut edits = Vec::with_capacity(moves.len());
        for (id, info) in moves {
            match self.reconfigure_output(id, info) {
                Ok(_) => edits.push(DisplayEdit::implicit(id)),
                Err(err) => {
                    warn!(output = ?id, error = %err, "failed to reflow neighbouring monitor")
                }
            }
        }
        edits
    }

    pub fn set_output_hdr_enabled(
        &mut self,
        name: &str,
        enabled: bool,
    ) -> Result<OutputSummary, String> {
        self.apply_monitor_set_with_hdr(
            name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(enabled),
            false,
            false,
        )
    }

    pub fn confirm_output_hdr(&mut self, name: &str) -> Result<OutputSummary, String> {
        let output = self.resolve_monitor_set_target(name)?;
        self.settle_display_transaction(name, output, DisplayAction::Confirm { output })
    }

    pub fn revert_output_hdr(&mut self, name: &str) -> Result<OutputSummary, String> {
        let output = self.resolve_monitor_set_target(name)?;
        self.settle_display_transaction(name, output, DisplayAction::Revert { output })
    }

    fn settle_display_transaction(
        &mut self,
        name: &str,
        output: OutputId,
        action: DisplayAction<super::display_transaction::DisplayPolicy>,
    ) -> Result<OutputSummary, String> {
        self.observe_staged_display_topology();
        match self.dispatch_display(action).rejected {
            Some(DisplayRejection::NothingPending) => {
                return Err(format!(
                    "no pending HDR confirmation for monitor `{}`",
                    name.trim()
                ));
            }
            Some(DisplayRejection::SessionInactive) => {
                return Err(
                    "cannot confirm display configuration while session VT is inactive".to_owned(),
                );
            }
            None => {}
        }
        self.outputs
            .get(output)
            .map(|m| m.info.clone())
            .ok_or_else(|| format!("unknown monitor `{}`", name.trim()))
    }

    pub fn tick_display_confirmations(&mut self, now: Instant) -> Vec<(OutputId, String)> {
        if self.display.transaction.staged().is_none() {
            return Vec::new();
        }
        self.dispatch_display(DisplayAction::Tick { now })
            .rolled_back
    }

    pub fn poll_hdr_runtime_events(&mut self) {
        let now = Instant::now();
        let _ = self.tick_display_confirmations(now);
        let _ = self.hdr_store.poll_debounced_write(now);
        self.flush_hdr_popover_runtime_events();
    }

    pub fn revert_all_pending_display_confirmations(&mut self) {
        let _ = self.dispatch_display(DisplayAction::Shutdown);
    }

    pub fn shutdown_hdr_state(&mut self) {
        self.revert_all_pending_display_confirmations();
        if let Err(err) = self.hdr_store.flush_pending_write() {
            warn!(error = %err, "failed to flush pending hdr.toml write during shutdown");
        }
    }

    pub fn set_hdr_capability_resolver(&mut self, resolver: Option<HdrCapabilityResolver>) {
        self.hdr_capability_resolver = resolver;
    }

    #[must_use]
    pub fn capture_force_hdr_capable_flags(&self) -> std::collections::HashMap<OutputId, bool> {
        self.outputs
            .iter()
            .map(|m| {
                let serial = (!m.info.serial.trim().is_empty()).then_some(m.info.serial.as_str());
                let force = self
                    .hdr_store
                    .output_config_for(&m.info.name, serial)
                    .is_some_and(|c| c.force_hdr_capable);
                (m.id, force)
            })
            .collect()
    }

    pub fn recompute_output_hdr_capability(
        &mut self,
        id: OutputId,
        prev_force_hint: Option<bool>,
    ) -> bool {
        let Some(summary) = self.outputs.get(id).map(|m| m.info.clone()) else {
            return false;
        };
        let serial = (!summary.serial.trim().is_empty()).then_some(summary.serial.as_str());
        let force = self
            .hdr_store
            .output_config_for(&summary.name, serial)
            .is_some_and(|c| c.force_hdr_capable);
        let prev_force = prev_force_hint.unwrap_or(false);

        if let Some(resolver) = self.hdr_capability_resolver.as_ref() {
            let capable = resolver(id, &summary, force);
            return self.set_output_hdr_capable(id, capable);
        }

        // Fallback when no hardware resolver is installed yet: react only to explicit
        // `force_hdr_capable` transitions without blindly overriding EDID-capable panels.
        if force && !prev_force {
            return self.set_output_hdr_capable(id, true);
        }
        let has_edid_hdr_meta = summary.edid_max_luminance_nits.is_some()
            || summary.edid_max_fall_nits.is_some()
            || summary.edid_min_luminance_10000th_nits.is_some();
        if !force && prev_force && !has_edid_hdr_meta {
            return self.set_output_hdr_capable(id, false);
        }
        false
    }

    pub fn recompute_all_output_hdr_capabilities(
        &mut self,
        prev_force_hints: Option<&std::collections::HashMap<OutputId, bool>>,
    ) {
        let ids: Vec<OutputId> = self.outputs.iter().map(|m| m.id).collect();
        for id in ids {
            let hint = prev_force_hints.and_then(|map| map.get(&id).copied());
            let _ = self.recompute_output_hdr_capability(id, hint);
        }
    }

    pub fn set_output_hdr_capable(&mut self, id: OutputId, capable: bool) -> bool {
        let Some((was_capable, summary_snapshot)) = self
            .outputs
            .get(id)
            .map(|m| (m.info.hdr_capable, m.info.clone()))
        else {
            return false;
        };
        if was_capable == capable {
            return false;
        }
        if let Some(managed) = self.outputs.get_mut(id) {
            managed.info.hdr_capable = capable;
        }
        if !capable && summary_snapshot.hdr_enabled {
            self.drop_hdr_after_capability_loss(id, summary_snapshot);
        } else {
            self.push_shell_state_snapshot();
        }
        true
    }

    fn drop_hdr_after_capability_loss(&mut self, id: OutputId, mut next: OutputSummary) {
        if self.display.transaction.is_awaiting(id)
            && self.report_display_apply_failure(
                id,
                "HDR is no longer available on this display; reverted to SDR",
            )
        {
            return;
        }
        next.hdr_capable = false;
        next.hdr_enabled = false;
        next.hdr_active = false;
        if let Ok(updated) = self.reconfigure_output(id, next) {
            if let Some(managed) = self.outputs.get_mut(id) {
                managed.pending_change = Some(pending_change_from_summary(&updated));
            }
            let topology = topology_from_summary(&updated);
            self.persist_display_output(id, &topology, HdrPersistence::Save(false));
        }
        self.set_output_hdr_active(id, false);
        self.notify_color_management_output_changed(id);
        self.invalidate_hdr_popover();
    }

    #[must_use]
    pub fn hdr_revert_remaining_secs(&self, output_id: OutputId, now: Instant) -> Option<u8> {
        self.display.transaction.remaining_secs(output_id, now)
    }

    pub(super) fn queue_hdr_revert_error(&mut self, output_name: &str, error_message: &str) {
        let truncated = crate::hdr_store::truncate_utf8(error_message, 1024);
        self.display.popover.push_error(output_name, truncated);
    }

    pub fn drain_hdr_revert_events(&mut self) -> Vec<(String, u8, String)> {
        self.display
            .popover
            .take_events()
            .into_iter()
            .map(|e| {
                let error = crate::hdr_store::truncate_utf8(&e.error, 1024).to_owned();
                (e.output_name, e.remaining_secs, error)
            })
            .collect()
    }

    pub(crate) fn queue_hdr_popover_command(
        &mut self,
        verb: HdrPopoverVerb,
        window: Option<kylver_core::WindowId>,
        output_name: String,
    ) {
        self.display.popover.request(HdrPopoverRequest {
            verb,
            window,
            output_name,
        });
    }

    pub fn drain_hdr_popover_commands(&mut self) -> Vec<(String, Option<u64>, String)> {
        self.display
            .popover
            .take_requests()
            .into_iter()
            .map(|r| {
                (
                    r.verb.as_str().to_owned(),
                    r.window.map(|w| w.0),
                    r.output_name,
                )
            })
            .collect()
    }

    #[must_use]
    pub fn build_hdr_popover_snapshot(
        &self,
        target_window_id: Option<kylver_core::WindowId>,
        output_name: Option<&str>,
    ) -> Option<HdrPopoverStateSnapshot> {
        let output = if let Some(name) = output_name.map(str::trim).filter(|s| !s.is_empty()) {
            self.outputs.output_by_name(name)
        } else if let Some(wid) = target_window_id {
            self.core
                .output_for_window(wid)
                .and_then(|oid| self.outputs.get(oid))
                .or_else(|| self.focused_output())
        } else {
            self.focused_output()
        }?;

        let serial = (!output.info.serial.trim().is_empty()).then_some(output.info.serial.as_str());
        let edid = edid_calibration_from_summary(&output.info);
        let output_config = self
            .hdr_store
            .output_config_for(&output.info.name, serial)
            .cloned()
            .unwrap_or_else(|| kylver_tokens::hdr::OutputHdrConfig {
                name: output.info.name.clone(),
                serial: serial.unwrap_or_default().to_owned(),
                ..kylver_tokens::hdr::OutputHdrConfig::default()
            });
        let output_calibration =
            self.hdr_store
                .effective_calibration(&output.info.name, serial, edid);

        let revert_pending = self
            .display
            .popover
            .status(&self.display.transaction, output.id, Instant::now())
            .map(|status| HdrRevertPendingSnapshot {
                output_name: status.output_name,
                remaining_secs: status.remaining_secs,
                error_message: status.notice,
            });

        let mut snap = HdrPopoverStateSnapshot {
            output_name: output.info.name.clone(),
            output_hdr_capable: output.info.hdr_capable,
            output_hdr_enabled: output.info.hdr_enabled,
            output_hdr_active: output.info.hdr_active,
            output_effective_peak_nits: output_calibration.effective_peak_nits.round() as u32,
            output_config,
            output_calibration,
            revert_pending,
            presets: builtin_hdr_presets().to_vec(),
            ..HdrPopoverStateSnapshot::default()
        };

        if let Some(wid) = target_window_id {
            if let Some(res) = self.resolve_window_hdr_on_output(wid, output.id) {
                let (app_id, title) = self
                    .windows
                    .get(&wid)
                    .map(super::managed_window_metadata)
                    .unwrap_or_default();
                let (is_hdr, transfer, primaries, max_nits) =
                    self.window_content_color_telemetry(wid);
                snap.target_window_id = Some(wid.0);
                snap.target_window_title = title;
                snap.target_app_id = app_id;
                snap.target_content_is_hdr = is_hdr;
                snap.target_content_transfer = transfer;
                snap.target_content_primaries = primaries;
                snap.target_content_max_nits = max_nits;
                snap.overridden_fields = res.resolved.overridden_fields;
                snap.ab_bypass = res.effective_ab_bypass;
                snap.inherited_from_window_title = res.inherited_from_window_title;
                snap.can_delete_saved_rule = res.can_delete_saved_rule;
                snap.resolved_window = res.resolved;
            }
            snap.save_scope_availability = self.window_save_scope_availability(wid, output.id);
        }

        Some(snap)
    }

    pub fn set_output_vrr_state(
        &mut self,
        output_id: OutputId,
        vrr_capable: bool,
        vrr_active: bool,
    ) -> bool {
        let Some(managed) = self.outputs.get_mut(output_id) else {
            return false;
        };
        let effective_active = vrr_capable && vrr_active;
        let capable_changed = managed.info.vrr_capable != vrr_capable;
        let active_changed = managed.info.vrr_active != effective_active;
        if !capable_changed && !active_changed {
            return false;
        }
        managed.info.vrr_capable = vrr_capable;
        managed.info.vrr_active = effective_active;
        if capable_changed {
            crate::output_management::sync_outputs(self);
        }
        true
    }

    #[must_use]
    pub fn take_pending_output_change(&mut self) -> Option<PendingOutputChange> {
        self.outputs.take_pending_change()
    }
}

pub(super) fn logical_rect(info: &OutputSummary) -> LogicalOutputRect {
    LogicalOutputRect {
        x: info.x,
        y: info.y,
        size: logical_output_size(info.width, info.height, info.scale_120, info.transform),
    }
}

#[cfg(test)]
mod hdr_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use std::time::Duration;

    use kylver_core::Size;
    use kylver_core::display_transaction::DISPLAY_CONFIRMATION_TIMEOUT;
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    use super::*;
    use crate::monitors::{MonitorConfigStore, SavedMonitorConfig};

    fn make_state_with_pair() -> (
        TempDir,
        Display<KylverState>,
        KylverState,
        OutputId,
        OutputId,
    ) {
        let tmp = TempDir::new().expect("tempdir");
        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-hdr-mc-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.monitor_store = MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"));
        state.hdr_store =
            crate::hdr_store::HdrConfigStore::load_from_path(tmp.path().join("hdr.toml"));
        let out1 = state.primary_output().expect("primary").id;
        state.outputs.get_mut(out1).expect("out1").info.name = "DP-1".to_owned();
        state.outputs.get_mut(out1).expect("out1").info.hdr_capable = true;
        let out2 = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            enabled: true,
            hdr_capable: true,
            ..OutputSummary::default()
        });
        (tmp, display, state, out1, out2)
    }

    #[test]
    fn hdr_enable_rejects_disabled_and_non_capable_outputs() {
        let (_tmp, _d, mut state, out1, out2) = make_state_with_pair();
        state.outputs.get_mut(out1).expect("out1").info.hdr_capable = false;
        let err_cap = state
            .set_output_hdr_enabled("DP-1", true)
            .expect_err("non-capable must fail");
        assert!(err_cap.contains("does not report HDR capability"));

        // Disable DP-2, then try to enable HDR while disabled.
        let mut dp2_off = state.outputs.get(out2).expect("out2").info.clone();
        dp2_off.enabled = false;
        state
            .reconfigure_output(out2, dp2_off)
            .expect("disable dp2");
        let err_dis = state
            .set_output_hdr_enabled("DP-2", true)
            .expect_err("disabled must fail");
        assert!(err_dis.contains("disabled monitor"));
    }

    #[test]
    fn pending_confirmation_defers_disk_write_preserves_previous_and_bypasses_validator_on_revert()
    {
        let (tmp, _d, mut state, out1, _out2) = make_state_with_pair();
        let reject_next = Arc::new(AtomicBool::new(true));
        let reject_flag = Arc::clone(&reject_next);
        state
            .output_management
            .set_validator(Some(Box::new(move |_| {
                if reject_flag.load(Ordering::SeqCst) {
                    Err("atomic TEST_ONLY bandwidth exceeded".to_owned())
                } else {
                    Ok(())
                }
            })));

        // Validator failure blocks enabling HDR before mutating OutputRegistry.
        let err = state
            .set_output_hdr_enabled("DP-1", true)
            .expect_err("validator must reject");
        assert!(err.contains("bandwidth exceeded"));
        assert!(!state.outputs.get(out1).expect("out1").info.hdr_enabled);

        reject_next.store(false, Ordering::SeqCst);
        let updated = state.set_output_hdr_enabled("DP-1", true).expect("arm hdr");
        assert!(updated.hdr_enabled);
        assert!(state.display_transaction().is_awaiting(out1));
        assert!(
            !MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"))
                .get("DP-1")
                .expect("saved")
                .hdr,
            "monitors.toml must stay false until confirmed"
        );

        // Re-applying scale mid-countdown preserves original confirmed `previous` config.
        let orig_prev = state.display_transaction().committed().clone();
        let _ = state
            .apply_monitor_set_with_hdr(
                "DP-1",
                None,
                None,
                None,
                Some(180),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                false,
                true,
            )
            .expect("reapply scale");
        assert_eq!(state.display_transaction().committed(), &orig_prev);

        // Revert MUST succeed even when validator rejects everything (e.g. inactive VT).
        reject_next.store(true, Ordering::SeqCst);
        let reverted = state
            .revert_output_hdr("DP-1")
            .expect("revert bypasses validator");
        assert!(!reverted.hdr_enabled);
        assert!(!state.display_transaction().is_awaiting(out1));

        // Expiry automatically reverts to SDR and persists hdr = false.
        reject_next.store(false, Ordering::SeqCst);
        let _ = state
            .set_output_hdr_enabled("DP-1", true)
            .expect("re-enable");
        let past_deadline = Instant::now() + DISPLAY_CONFIRMATION_TIMEOUT + Duration::from_secs(1);
        let expired = state.tick_display_confirmations(past_deadline);
        assert_eq!(expired, vec![(out1, "DP-1".to_owned())]);
        assert!(!state.outputs.get(out1).expect("out1").info.hdr_enabled);

        // Confirm persists hdr = true to monitors.toml.
        let _ = state
            .set_output_hdr_enabled("DP-1", true)
            .expect("re-enable");
        let confirmed = state.confirm_output_hdr("DP-1").expect("confirm");
        assert!(confirmed.hdr_enabled);
        assert!(
            MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"))
                .get("DP-1")
                .expect("saved")
                .hdr
        );
    }

    #[test]
    fn revert_falls_back_to_independent_sdr_when_previous_disabled_would_leave_zero_outputs() {
        let (_tmp, _d, mut state, out1, out2) = make_state_with_pair();
        let mut dp1_off = state.outputs.get(out1).expect("out1").info.clone();
        dp1_off.enabled = false;
        state
            .reconfigure_output(out1, dp1_off)
            .expect("disable dp1");
        let _ = state
            .apply_monitor_layout(&[kylver_protocol::ipc::MonitorLayoutEntry {
                name: "DP-1".to_owned(),
                enabled: Some(true),
                hdr: Some(true),
                ..Default::default()
            }])
            .expect("arm hdr");

        let _ = state.remove_output(out2);
        let reverted = &state.outputs.get(out1).expect("out1").info;
        assert!(reverted.enabled, "must stay enabled in independent SDR");
        assert!(reverted.mirror_of.is_none());
        assert!(!reverted.hdr_enabled);
        assert!(state.display_transaction().staged().is_none());
    }

    #[test]
    fn capability_loss_and_mid_countdown_disable_prune_confirmations() {
        let (_tmp, _d, mut state, out1, out2) = make_state_with_pair();
        let _ = state.set_output_hdr_enabled("DP-1", true).expect("arm");
        assert!(state.set_output_hdr_capable(out1, false));
        assert!(!state.outputs.get(out1).expect("out1").info.hdr_enabled);
        assert!(state.display_transaction().staged().is_none());

        let _ = state.set_output_hdr_enabled("DP-2", true).expect("arm dp2");
        let mut dp2_off = state.outputs.get(out2).expect("out2").info.clone();
        dp2_off.enabled = false;
        state
            .reconfigure_output(out2, dp2_off)
            .expect("disable dp2");
        assert!(!state.display_transaction().is_awaiting(out2));
        assert!(!state.outputs.get(out2).expect("out2").info.hdr_enabled);

        // Stale `hdr = true` in monitors.toml must NEVER cause revert target to stay in HDR.
        state.outputs.get_mut(out1).expect("out1").info.hdr_capable = true;
        state
            .monitor_store
            .upsert_and_save(SavedMonitorConfig {
                name: "DP-1".to_owned(),
                hdr: true,
                ..SavedMonitorConfig::default()
            })
            .expect("seed stale hdr=true");
        let _ = state.set_output_hdr_enabled("DP-1", true).expect("arm dp1");
        assert!(
            !state
                .display_transaction()
                .committed()
                .get(out1)
                .expect("committed")
                .hdr,
            "revert target must always force hdr = false"
        );
        let reverted = state.revert_output_hdr("DP-1").expect("revert dp1");
        assert!(!reverted.hdr_enabled);
    }

    #[test]
    fn unseeded_force_hdr_capable_true_to_false_tears_down_hdr() {
        let (tmp, _d, mut state, out1, _out2) = make_state_with_pair();
        let hdr_path = tmp.path().join("hdr.toml");
        std::fs::write(
            &hdr_path,
            "[[outputs]]\nname = \"DP-1\"\nforce_hdr_capable = true\n",
        )
        .expect("write initial hdr.toml");
        state.hdr_store = crate::hdr_store::HdrConfigStore::load_from_path(&hdr_path);
        let _ = state.set_output_hdr_enabled("DP-1", true).expect("arm dp1");

        let prev_flags = state.capture_force_hdr_capable_flags();
        assert_eq!(prev_flags.get(&out1).copied(), Some(true));

        // Flip `force_hdr_capable` to false on disk and reload.
        std::fs::write(
            &hdr_path,
            "[[outputs]]\nname = \"DP-1\"\nforce_hdr_capable = false\n",
        )
        .expect("update hdr.toml");
        let _ = state.hdr_store.reload_force().expect("reload");
        state.recompute_all_output_hdr_capabilities(Some(&prev_flags));

        assert!(!state.outputs.get(out1).expect("out1").info.hdr_capable);
        assert!(!state.outputs.get(out1).expect("out1").info.hdr_enabled);
        assert!(state.display_transaction().staged().is_none());
    }

    #[test]
    fn disable_with_hdr_none_preserves_confirmed_hdr_and_prunes_unconfirmed() {
        let (_tmp, _d, mut state, out1, _out2) = make_state_with_pair();
        state.outputs.get_mut(out1).expect("out1").info.hdr_capable = true;

        // 1. Confirmed HDR must persist in monitors.toml when disabling with `hdr: None`.
        let _ = state
            .apply_monitor_set_with_hdr(
                "DP-1",
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                None,
                None,
                Some(true),
                true,
                true,
            )
            .expect("confirm hdr on dp1");
        let _ = state
            .apply_monitor_set_with_hdr(
                "DP-1",
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                false,
                true,
            )
            .expect("disable dp1 with hdr=None");
        assert!(
            state
                .monitor_store
                .get_for_output("DP-1", None)
                .is_some_and(|c| c.hdr),
            "confirmed hdr=true must remain saved in monitors.toml after disable with hdr=None"
        );
        assert!(!state.outputs.get(out1).expect("out1").info.hdr_active);

        // 2. Unconfirmed HDR must be pruned and save hdr=false when disabled with `hdr: None`.
        let _ = state
            .apply_monitor_set_with_hdr(
                "DP-1",
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                None,
                None,
                Some(false),
                false,
                true,
            )
            .expect("re-enable dp1 sdr");
        let _ = state.set_output_hdr_enabled("DP-1", true).expect("arm dp1");
        assert!(state.display_transaction().is_awaiting(out1));
        let _ = state
            .apply_monitor_set_with_hdr(
                "DP-1",
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(false),
                None,
                None,
                None,
                false,
                true,
            )
            .expect("disable unconfirmed dp1");
        assert!(!state.display_transaction().is_awaiting(out1));
        assert!(
            state
                .monitor_store
                .get_for_output("DP-1", None)
                .is_some_and(|c| !c.hdr),
            "unconfirmed hdr must not persist as hdr=true on disable"
        );
    }
}
