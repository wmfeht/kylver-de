// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{OutputSummary, TearingPolicy, VrrMode};
use kylver_services::DEFAULT_BRIGHTNESS_WRITE_HOLDOFF;

use super::{
    DISPLAY_REVERT_TIMEOUT_SECS, DisplayRevertPending, SettingsState, default_selected_display,
};
use crate::controls::{LogicalMonitorRect, reflow_outputs_after_resize};
use crate::display_identity::display_identity_for;
use crate::host::{DisplaysSnapshot, NightLightSettings, build_monitor_set_command};

pub(crate) const DISPLAY_IDENTIFY_TIMEOUT: Duration = Duration::from_millis(4_000);

#[derive(Default)]
pub(crate) struct DisplayIdentifyLease {
    host: Option<std::sync::Arc<dyn crate::host::KylverSettingsHost>>,
    expires_at: Option<Instant>,
}

impl DisplayIdentifyLease {
    pub(crate) fn arm(
        &mut self,
        host: &std::sync::Arc<dyn crate::host::KylverSettingsHost>,
        now: Instant,
    ) {
        self.host = Some(std::sync::Arc::clone(host));
        self.expires_at = Some(now + DISPLAY_IDENTIFY_TIMEOUT);
    }

    pub(crate) fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|due| now >= due)
    }

    pub(crate) fn clear(&mut self) {
        self.expires_at = None;
        if let Some(host) = self.host.take()
            && let Err(err) = host.clear_display_identify()
        {
            tracing::debug!(error = %err, "failed to clear display identify overlay");
        }
    }
}

impl Drop for DisplayIdentifyLease {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BrightnessHoldKey {
    Backlight,
    Ddc(String),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BrightnessHold {
    pub(crate) target: u32,
    pub(crate) pre_write_value: Option<u32>,
    pub(crate) recorded_at: Instant,
}

fn should_release_hold(hold: &BrightnessHold, observed: u32) -> bool {
    observed == hold.target || hold.pre_write_value.is_some_and(|pre| observed != pre)
}

type EditableFields<'a> = (
    u32,
    u32,
    u32,
    u32,
    u8,
    i32,
    i32,
    Option<&'a str>,
    bool,
    VrrMode,
    TearingPolicy,
    bool,
);

type NonHdrEditableFields<'a> = (
    u32,
    u32,
    u32,
    u32,
    u8,
    i32,
    i32,
    Option<&'a str>,
    bool,
    VrrMode,
    TearingPolicy,
);

fn normalized_mirror(output: &OutputSummary) -> Option<&str> {
    output
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_independent(output: &OutputSummary) -> bool {
    output.enabled && normalized_mirror(output).is_none()
}

fn editable_fields(output: &OutputSummary) -> EditableFields<'_> {
    (
        output.width,
        output.height,
        output.refresh_mhz,
        output.scale_120,
        output.transform,
        output.x,
        output.y,
        normalized_mirror(output),
        output.enabled,
        output.vrr,
        output.tearing,
        output.hdr_enabled,
    )
}

fn non_hdr_editable_fields(output: &OutputSummary) -> NonHdrEditableFields<'_> {
    (
        output.width,
        output.height,
        output.refresh_mhz,
        output.scale_120,
        output.transform,
        output.x,
        output.y,
        normalized_mirror(output),
        output.enabled,
        output.vrr,
        output.tearing,
    )
}

fn editable_differs(a: &OutputSummary, b: &OutputSummary) -> bool {
    editable_fields(a) != editable_fields(b)
}

fn non_hdr_editable_differs(a: &OutputSummary, b: &OutputSummary) -> bool {
    non_hdr_editable_fields(a) != non_hdr_editable_fields(b)
}

fn sync_readonly_telemetry(dst: &mut OutputSummary, src: &OutputSummary) {
    dst.vrr_active = src.vrr_active;
    dst.hdr_capable = src.hdr_capable;
    dst.hdr_active = src.hdr_active;
    dst.edid_max_luminance_nits = src.edid_max_luminance_nits;
    dst.edid_max_fall_nits = src.edid_max_fall_nits;
    dst.edid_min_luminance_10000th_nits = src.edid_min_luminance_10000th_nits;
    dst.effective_peak_nits = src.effective_peak_nits;
    dst.output_bpc = src.output_bpc;
    dst.hdr_revert_remaining_secs = src.hdr_revert_remaining_secs;
}

fn pending_hdr_outputs(outputs: &[OutputSummary]) -> (BTreeSet<String>, Option<u8>) {
    let mut set = BTreeSet::new();
    let mut max_secs: Option<u8> = None;
    for out in outputs {
        if let Some(secs) = out.hdr_revert_remaining_secs {
            set.insert(out.name.clone());
            max_secs = Some(max_secs.map_or(secs, |cur| cur.max(secs)));
        }
    }
    (set, max_secs)
}

fn record_first_err(first_err: &mut Option<String>, result: Result<OutputSummary, String>) {
    if let Err(err) = result {
        tracing::warn!(error = %err, "kylver-settings monitor command failed");
        if first_err.is_none() {
            *first_err = Some(err);
        }
    }
}

fn revert_sort_rank(output: &OutputSummary) -> u8 {
    if is_independent(output) {
        0
    } else if output.enabled {
        1
    } else {
        2
    }
}

impl SettingsState {
    pub fn refresh_displays(&mut self) {
        let prev_live = self.displays.outputs.clone();
        let had_unsaved_draft = self.display_draft_has_changes();
        let mut next = self.host.load_displays();
        let _ = self.drain_async_brightness_errors();
        self.apply_brightness_holds(&mut next, Instant::now());
        self.displays = next;
        self.reconcile_display_draft(had_unsaved_draft);
        self.refresh_wallpaper_hdr_cache();
        let _ = self.sync_compositor_hdr_revert_state(&prev_live);
        let _ = self.reconcile_calibration_with_live_outputs();
    }

    pub(crate) fn poll_displays(&mut self) -> bool {
        let now = Instant::now();
        let identify_expired = self.tick_display_identify_expiry(now);
        let prev_live = self.displays.outputs.clone();
        let mut next = self.host.load_displays();
        let had_error = self.drain_async_brightness_errors();
        self.apply_brightness_holds(&mut next, now);
        if !had_error && next == self.displays {
            let revert_changed = self.sync_compositor_hdr_revert_state(&prev_live);
            let cal_changed = self.reconcile_calibration_with_live_outputs();
            return identify_expired || revert_changed || cal_changed;
        }
        let had_unsaved_draft = self.display_draft_has_changes();
        self.displays = next;
        self.reconcile_display_draft(had_unsaved_draft);
        self.refresh_wallpaper_hdr_cache();
        let _ = self.sync_compositor_hdr_revert_state(&prev_live);
        let _ = self.reconcile_calibration_with_live_outputs();
        true
    }

    fn reconcile_calibration_with_live_outputs(&mut self) -> bool {
        let Some(output_name) = self
            .hdr
            .calibration_wizard
            .is_active()
            .then(|| {
                self.hdr
                    .calibration_wizard
                    .active_output()
                    .map(str::to_owned)
            })
            .flatten()
        else {
            return false;
        };
        let prev_step = self.hdr.calibration_wizard.step_kind();
        let live_hdr = self
            .displays
            .outputs
            .iter()
            .find(|o| o.name == output_name)
            .map(|o| o.hdr_enabled);
        match live_hdr {
            None => self.notify_calibration_output_disconnected(&output_name),
            Some(hdr_enabled) if self.hdr.calibration_wizard.output_hdr_enabled != hdr_enabled => {
                self.notify_calibration_output_mode_changed(&output_name, hdr_enabled);
            }
            Some(_) => return false,
        }
        self.hdr.calibration_wizard.step_kind() != prev_step
    }

    fn drain_async_brightness_errors(&mut self) -> bool {
        let errors = self.host.take_brightness_errors();
        if errors.is_empty() {
            return false;
        }
        for (target, err) in errors {
            let host_held = self.host.is_brightness_held(target.as_deref());
            let key = match target {
                None => BrightnessHoldKey::Backlight,
                Some(connector) => BrightnessHoldKey::Ddc(connector),
            };
            if !host_held {
                self.brightness_holds.remove(&key);
            }
            self.save_error = Some(err);
            self.clear_status_banner();
        }
        true
    }

    fn apply_brightness_holds(&mut self, next: &mut DisplaysSnapshot, now: Instant) {
        let host = &self.host;
        self.brightness_holds.retain(|key, hold| {
            if now.saturating_duration_since(hold.recorded_at) >= DEFAULT_BRIGHTNESS_WRITE_HOLDOFF {
                return false;
            }
            let host_key = match key {
                BrightnessHoldKey::Backlight => None,
                BrightnessHoldKey::Ddc(connector) => Some(connector.as_str()),
            };
            let host_held = host.is_brightness_held(host_key);
            match key {
                BrightnessHoldKey::Backlight => {
                    if !next.backlight.available {
                        return false;
                    }
                    if !host_held && should_release_hold(hold, next.backlight.percent) {
                        return false;
                    }
                    next.backlight.percent = hold.target;
                    true
                }
                BrightnessHoldKey::Ddc(connector) => {
                    let Some(slot) = next.ddc_brightness.get_mut(connector) else {
                        return false;
                    };
                    if !host_held && should_release_hold(hold, *slot) {
                        return false;
                    }
                    *slot = hold.target;
                    true
                }
            }
        });
    }

    fn upsert_brightness_hold(
        &mut self,
        key: BrightnessHoldKey,
        target: u32,
        fallback_pre_write: Option<u32>,
    ) {
        let pre_write_value = self
            .brightness_holds
            .get(&key)
            .map_or(fallback_pre_write, |h| h.pre_write_value);
        self.brightness_holds.insert(
            key,
            BrightnessHold {
                target,
                pre_write_value,
                recorded_at: Instant::now(),
            },
        );
    }

    fn reconcile_display_draft(&mut self, had_unsaved_draft: bool) {
        if !had_unsaved_draft || self.display_draft_outputs.is_empty() {
            self.display_draft_outputs = self.displays.outputs.clone();
        } else {
            let live_names: BTreeSet<&str> = self
                .displays
                .outputs
                .iter()
                .map(|o| o.name.as_str())
                .collect();
            let mut next_drafts = Vec::with_capacity(self.displays.outputs.len());
            for live in &self.displays.outputs {
                if let Some(mut draft) = self
                    .display_draft_outputs
                    .iter()
                    .find(|d| d.name == live.name)
                    .cloned()
                {
                    sync_readonly_telemetry(&mut draft, live);
                    if normalized_mirror(&draft).is_some_and(|target| !live_names.contains(target))
                    {
                        draft.mirror_of = None;
                    }
                    next_drafts.push(draft);
                } else {
                    next_drafts.push(live.clone());
                }
            }
            self.display_draft_outputs = next_drafts;
        }
        if self
            .selected_display_connector
            .as_deref()
            .is_none_or(|name| !self.displays.outputs.iter().any(|o| o.name == name))
        {
            self.selected_display_connector = default_selected_display(&self.displays.outputs);
        }
        if self
            .display_canvas_state
            .identify_target
            .as_deref()
            .is_some_and(|name| !self.displays.outputs.iter().any(|o| o.name == name))
        {
            self.clear_display_identify();
        }
        if self
            .display_canvas_state
            .dragging_name
            .as_deref()
            .is_some_and(|name| !self.displays.outputs.iter().any(|o| o.name == name))
        {
            self.display_canvas_state.dragging_name = None;
            self.display_canvas_state.drag_preview_logical = None;
        }
    }

    pub(crate) fn sync_compositor_hdr_revert_state(&mut self, prev_live: &[OutputSummary]) -> bool {
        let (active_hdr, max_hdr_secs) = pending_hdr_outputs(&self.displays.outputs);
        let Some(pending) = self.display_revert_pending.as_mut() else {
            if active_hdr.is_empty() {
                return false;
            }
            let mut previous_outputs = self.displays.outputs.clone();
            for out in &mut previous_outputs {
                if active_hdr.contains(&out.name) {
                    out.hdr_enabled = false;
                    out.hdr_active = false;
                    out.hdr_revert_remaining_secs = None;
                }
            }
            self.open_choice = None;
            self.close_font_pickers();
            self.display_revert_pending = Some(DisplayRevertPending {
                previous_outputs,
                remaining_secs: max_hdr_secs.unwrap_or(DISPLAY_REVERT_TIMEOUT_SECS),
                last_tick: Instant::now(),
                compositor_hdr_outputs: active_hdr,
                pre_hdr_local_revert_outputs: BTreeSet::new(),
                has_local_non_hdr_changes: false,
            });
            return true;
        };

        let mut changed = pending.compositor_hdr_outputs != active_hdr;
        let prev_compositor = pending.compositor_hdr_outputs.clone();
        changed |=
            Self::record_entering_hdr_outputs(pending, &active_hdr, &prev_compositor, prev_live);
        changed |= prune_settled_hdr_outputs(
            pending,
            &active_hdr,
            &prev_compositor,
            &self.displays.outputs,
        );
        pending.compositor_hdr_outputs = active_hdr;
        changed |= sync_pending_countdown(pending, max_hdr_secs);
        changed |= recompute_local_non_hdr_flag(pending, &self.displays.outputs);

        let settled = pending.compositor_hdr_outputs.is_empty();
        let finished = settled && !pending.has_local_non_hdr_changes;
        if finished {
            self.display_revert_pending = None;
        }
        if settled && hotplug_rolled_back(&prev_compositor, prev_live, &self.displays.outputs) {
            self.set_status_banner_for_page(
                "Displays changed; unconfirmed display settings were reverted".to_owned(),
                super::SettingsPage::Displays,
            );
        }
        changed || finished
    }

    fn record_entering_hdr_outputs(
        pending: &mut DisplayRevertPending,
        active_hdr: &BTreeSet<String>,
        prev_compositor: &BTreeSet<String>,
        prev_live: &[OutputSummary],
    ) -> bool {
        if !pending.has_local_non_hdr_changes {
            return false;
        }
        let mut changed = false;
        for name in active_hdr.difference(prev_compositor) {
            let had_non_hdr_diff = prev_live
                .iter()
                .find(|o| o.name == *name)
                .zip(pending.previous_outputs.iter().find(|b| b.name == *name))
                .is_some_and(|(prev, base)| non_hdr_editable_differs(prev, base));
            if had_non_hdr_diff && pending.pre_hdr_local_revert_outputs.insert(name.clone()) {
                changed = true;
            }
        }
        changed
    }

    // ── Displays & Color Page Mutations ───────────────────────────────────────

    fn has_display_output(&self, connector: &str) -> bool {
        self.display_draft_outputs
            .iter()
            .any(|o| o.name == connector)
            || self.displays.outputs.iter().any(|o| o.name == connector)
    }

    pub fn select_display(&mut self, connector: &str) {
        if self.has_display_output(connector) {
            if self.selected_display_connector.as_deref() != Some(connector) {
                self.clear_display_identify();
                self.dispatch_color_profile_event(
                    crate::pages::displays::color_profile_state::ColorProfileEvent::SelectedOutputChanged {
                        output: connector.to_owned(),
                    },
                );
            }
            self.selected_display_connector = Some(connector.to_owned());
        }
    }

    pub fn identify_display(&mut self, connector: &str) {
        if self.display_canvas_state.identify_target.as_deref() == Some(connector) {
            self.clear_display_identify();
            return;
        }
        if !self.has_display_output(connector) {
            return;
        }
        let outputs = if self.display_draft_outputs.is_empty() {
            &self.displays.outputs
        } else {
            &self.display_draft_outputs
        };
        let Some(identity) = display_identity_for(outputs, connector) else {
            return;
        };
        let serial = outputs
            .iter()
            .find(|o| o.name == connector)
            .map(|o| o.serial.trim())
            .filter(|s| !s.is_empty());
        let detail = serial
            .filter(|s| !identity.name.contains(s))
            .map(|s| format!("S/N {s}"));
        let request = crate::host::DisplayIdentifyRequest {
            number: identity.number as u32,
            label: identity.name,
            output: identity.connector,
            detail,
        };
        match self.host.show_display_identify(&request) {
            Ok(()) => {
                self.display_canvas_state.identify_target = Some(connector.to_owned());
                self.hardware_ops
                    .display_identify_lease
                    .arm(&self.host, Instant::now());
            }
            Err(err) => {
                tracing::debug!(error = %err, connector, "failed to show display identify overlay");
                self.clear_display_identify();
            }
        }
    }

    pub(crate) fn tick_display_identify_expiry(&mut self, now: Instant) -> bool {
        if self.hardware_ops.display_identify_lease.is_expired(now) {
            self.clear_display_identify();
            return true;
        }
        false
    }

    pub(crate) fn clear_display_identify(&mut self) {
        self.display_canvas_state.identify_target = None;
        self.hardware_ops.display_identify_lease.clear();
    }

    #[must_use]
    pub fn selected_display_draft(&self) -> Option<&OutputSummary> {
        let target = self.selected_display_connector.as_deref()?;
        self.display_draft_outputs.iter().find(|o| o.name == target)
    }

    #[must_use]
    pub fn selected_display_live(&self) -> Option<&OutputSummary> {
        let target = self.selected_display_connector.as_deref()?;
        self.displays.outputs.iter().find(|o| o.name == target)
    }

    #[must_use]
    pub fn display_draft_has_changes(&self) -> bool {
        if self.display_draft_outputs.len() != self.displays.outputs.len() {
            return true;
        }
        self.display_draft_outputs
            .iter()
            .zip(&self.displays.outputs)
            .any(|(draft, live)| draft.name != live.name || editable_differs(draft, live))
    }

    pub fn reset_display_draft(&mut self) {
        self.display_draft_outputs = self.displays.outputs.clone();
    }

    pub fn update_display_draft(
        &mut self,
        connector: &str,
        mutate: impl FnOnce(&mut OutputSummary),
    ) {
        let Some(idx) = self
            .display_draft_outputs
            .iter()
            .position(|o| o.name == connector)
        else {
            return;
        };
        let was_independent = is_independent(&self.display_draft_outputs[idx]);
        let old_rect = LogicalMonitorRect::from_output(&self.display_draft_outputs[idx]);

        mutate(&mut self.display_draft_outputs[idx]);

        let updated = &self.display_draft_outputs[idx];
        if was_independent
            && is_independent(updated)
            && updated.x == old_rect.x
            && updated.y == old_rect.y
        {
            let new_rect = LogicalMonitorRect::from_output(updated);
            if new_rect.width != old_rect.width || new_rect.height != old_rect.height {
                reflow_outputs_after_resize(
                    &mut self.display_draft_outputs,
                    connector,
                    &old_rect,
                    &new_rect,
                );
            }
        }
    }

    pub fn apply_display_draft(&mut self) {
        let previous_outputs = self.resolve_apply_baseline();
        let pre_apply_live = self.displays.outputs.clone();
        let staged = self.display_draft_outputs.clone();
        if let Some(locked_output) = self.locked_hdr_polarity_output(&staged) {
            self.guard_calibration_unlocked(Some(&locked_output));
            return;
        }
        match self.host.save_display_layout(&staged) {
            Ok(()) => self.finish_display_apply(previous_outputs, &staged),
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings display layout apply failed");
                self.reconcile_failed_display_apply(err, &previous_outputs, &pre_apply_live);
            }
        }
    }

    fn resolve_apply_baseline(&self) -> Vec<OutputSummary> {
        let Some(pending) = self.display_revert_pending.as_ref() else {
            return self.displays.outputs.clone();
        };
        if pending.has_local_non_hdr_changes {
            return pending.previous_outputs.clone();
        }
        let mut baseline = self.displays.outputs.clone();
        for out in &mut baseline {
            if pending.compositor_hdr_outputs.contains(&out.name) {
                out.hdr_enabled = false;
                out.hdr_active = false;
                out.hdr_revert_remaining_secs = None;
            }
        }
        baseline
    }

    fn finish_display_apply(
        &mut self,
        previous_outputs: Vec<OutputSummary>,
        staged: &[OutputSummary],
    ) {
        self.save_error = None;
        self.clear_status_banner();
        self.displays = self.host.load_displays();
        self.display_draft_outputs = self.displays.outputs.clone();
        let (compositor_hdr_outputs, _) = pending_hdr_outputs(&self.displays.outputs);
        let pre_hdr_local_revert_outputs =
            compute_pre_hdr_local_outputs(&compositor_hdr_outputs, staged, &previous_outputs);
        let has_local_non_hdr_changes = !pre_hdr_local_revert_outputs.is_empty()
            || staged.iter().any(|out| {
                !compositor_hdr_outputs.contains(&out.name)
                    && previous_outputs
                        .iter()
                        .find(|base| base.name == out.name)
                        .is_some_and(|base| editable_differs(out, base))
            });
        if compositor_hdr_outputs.is_empty() && !has_local_non_hdr_changes {
            self.display_revert_pending = None;
            return;
        }
        self.open_choice = None;
        self.close_font_pickers();
        self.display_revert_pending = Some(DisplayRevertPending {
            previous_outputs,
            remaining_secs: DISPLAY_REVERT_TIMEOUT_SECS,
            last_tick: Instant::now(),
            compositor_hdr_outputs,
            pre_hdr_local_revert_outputs,
            has_local_non_hdr_changes,
        });
    }

    fn locked_hdr_polarity_output(&self, staged: &[OutputSummary]) -> Option<String> {
        staged.iter().find_map(|draft| {
            let locked = self.is_calibration_mutation_locked(Some(&draft.name));
            let hdr_changed = self
                .displays
                .outputs
                .iter()
                .find(|live| live.name == draft.name)
                .is_some_and(|live| live.hdr_enabled != draft.hdr_enabled);
            (locked && hdr_changed).then(|| draft.name.clone())
        })
    }

    pub(crate) fn reconcile_failed_display_apply(
        &mut self,
        err: String,
        previous_outputs: &[OutputSummary],
        pre_apply_live: &[OutputSummary],
    ) {
        self.clear_status_banner();
        let _ = self.poll_displays();
        let remaining = remaining_changed_outputs(&self.displays.outputs, pre_apply_live);
        if remaining.is_empty() {
            self.save_error = Some(err);
            return;
        }
        let (compositor_hdr_outputs, _) = pending_hdr_outputs(&self.displays.outputs);
        let pre_hdr_local_revert_outputs = compute_pre_hdr_local_outputs(
            &compositor_hdr_outputs,
            &self.displays.outputs,
            previous_outputs,
        );
        let has_local_non_hdr_changes = !pre_hdr_local_revert_outputs.is_empty()
            || self.displays.outputs.iter().any(|out| {
                !compositor_hdr_outputs.contains(&out.name)
                    && previous_outputs
                        .iter()
                        .find(|base| base.name == out.name)
                        .is_some_and(|base| editable_differs(out, base))
            });
        self.open_choice = None;
        self.close_font_pickers();
        self.display_revert_pending = Some(DisplayRevertPending {
            previous_outputs: previous_outputs.to_vec(),
            remaining_secs: DISPLAY_REVERT_TIMEOUT_SECS,
            last_tick: Instant::now(),
            compositor_hdr_outputs,
            pre_hdr_local_revert_outputs,
            has_local_non_hdr_changes,
        });
        self.save_error = Some(format!(
            "{err} (remaining changes on: {})",
            remaining.join(", ")
        ));
    }

    pub fn keep_display_changes(&mut self) {
        let Some(pending) = self.display_revert_pending.take() else {
            return;
        };
        let mut first_err = None;
        for name in &pending.compositor_hdr_outputs {
            record_first_err(&mut first_err, self.host.confirm_monitor(name));
        }
        match first_err {
            None => {
                self.save_error = None;
                self.set_status_banner("Display changes kept".to_owned());
            }
            Some(err) => {
                self.record_host_result(Err(err), None);
            }
        }
        self.refresh_displays();
    }

    pub fn revert_display_changes(&mut self) {
        let Some(pending) = self.display_revert_pending.take() else {
            return;
        };
        let mut first_err = None;
        if pending.has_local_non_hdr_changes {
            // Phase 1: restore independent non-HDR-pending outputs so swaps never drop the last
            // active display.
            for output in &pending.previous_outputs {
                if !pending.compositor_hdr_outputs.contains(&output.name) && is_independent(output)
                {
                    record_first_err(
                        &mut first_err,
                        self.host
                            .apply_monitor_command(build_monitor_set_command(output, true, true)),
                    );
                }
            }
        }
        // Phase 2: revert every pending compositor HDR confirmation.
        for name in &pending.compositor_hdr_outputs {
            record_first_err(&mut first_err, self.host.revert_monitor(name));
        }
        if pending.has_local_non_hdr_changes {
            // Phase 3: restore non-compositor outputs plus pre-HDR locally edited outputs whose
            // live state still differs from `previous_outputs` (independent -> mirrored -> disabled).
            let live_after_p2 = self.host.load_displays().outputs;
            let mut phase3: Vec<&OutputSummary> = pending
                .previous_outputs
                .iter()
                .filter(|output| {
                    let in_scope = !pending.compositor_hdr_outputs.contains(&output.name)
                        || pending.pre_hdr_local_revert_outputs.contains(&output.name);
                    in_scope
                        && live_after_p2
                            .iter()
                            .find(|live| live.name == output.name)
                            .is_none_or(|live| editable_differs(live, output))
                })
                .collect();
            phase3.sort_by_key(|o| revert_sort_rank(o));
            for output in phase3 {
                record_first_err(
                    &mut first_err,
                    self.host
                        .apply_monitor_command(build_monitor_set_command(output, true, true)),
                );
            }
        }
        self.record_host_result(
            first_err.map_or(Ok(()), Err),
            Some("Reverted display settings to previous configuration".to_owned()),
        );
        let prev_live = self.displays.outputs.clone();
        self.displays = self.host.load_displays();
        self.display_draft_outputs = self.displays.outputs.clone();
        let _ = self.sync_compositor_hdr_revert_state(&prev_live);
    }

    pub fn tick_display_revert_countdown(&mut self, now: Instant) -> bool {
        let Some(pending) = self.display_revert_pending.as_mut() else {
            return false;
        };
        let elapsed_secs = now.saturating_duration_since(pending.last_tick).as_secs();
        if elapsed_secs == 0 {
            return false;
        }
        let step = elapsed_secs.min(u64::from(u8::MAX)) as u8;
        pending.last_tick += Duration::from_secs(elapsed_secs);
        pending.remaining_secs = pending.remaining_secs.saturating_sub(step);
        if pending.remaining_secs == 0 {
            if !pending.has_local_non_hdr_changes {
                let _ = self.poll_displays();
            } else if pending.compositor_hdr_outputs.is_empty() {
                self.revert_display_changes();
            } else {
                self.expire_shared_display_countdown();
            }
        }
        true
    }

    // The compositor pauses its countdown off-VT, so wait for it instead of reverting early.
    fn expire_shared_display_countdown(&mut self) {
        let _ = self.poll_displays();
        if self
            .display_revert_pending
            .as_ref()
            .is_some_and(|pending| pending.compositor_hdr_outputs.is_empty())
        {
            self.revert_display_changes();
        }
    }

    fn record_display_update<T>(
        &mut self,
        result: Result<T, String>,
        apply: impl FnOnce(&mut DisplaysSnapshot, T),
    ) {
        match result {
            Ok(updated) => {
                apply(&mut self.displays, updated);
                self.save_error = None;
            }
            Err(err) => {
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    pub fn set_display_backlight(&mut self, percent: u32) {
        let clamped = percent.clamp(1, 100);
        let prev_percent = self.displays.backlight.percent;
        let was_available = self.displays.backlight.available;
        if was_available {
            self.displays.backlight.percent = clamped;
            self.upsert_brightness_hold(BrightnessHoldKey::Backlight, clamped, Some(prev_percent));
        }
        match self.host.set_backlight_percent(clamped) {
            Ok(status) => {
                if status.available {
                    self.upsert_brightness_hold(
                        BrightnessHoldKey::Backlight,
                        status.percent,
                        was_available.then_some(prev_percent),
                    );
                } else {
                    self.brightness_holds.remove(&BrightnessHoldKey::Backlight);
                }
                self.displays.backlight = status;
                self.save_error = None;
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings backlight update failed");
                self.brightness_holds.remove(&BrightnessHoldKey::Backlight);
                if was_available {
                    self.displays.backlight.percent = prev_percent;
                }
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    pub fn set_display_ddc_brightness(&mut self, connector: &str, percent: u32) {
        let clamped = percent.min(100);
        let key = BrightnessHoldKey::Ddc(connector.to_owned());
        let prev = self
            .displays
            .ddc_brightness
            .insert(connector.to_owned(), clamped);
        self.upsert_brightness_hold(key.clone(), clamped, prev);
        match self.host.set_ddc_brightness(connector, clamped) {
            Ok(updated) => {
                self.displays
                    .ddc_brightness
                    .insert(connector.to_owned(), updated);
                self.upsert_brightness_hold(key, updated, prev);
                self.save_error = None;
            }
            Err(err) => {
                tracing::warn!(error = %err, connector, "kylver-settings DDC brightness update failed");
                self.brightness_holds.remove(&key);
                match prev {
                    Some(old) => {
                        self.displays
                            .ddc_brightness
                            .insert(connector.to_owned(), old);
                    }
                    None => {
                        self.displays.ddc_brightness.remove(connector);
                    }
                }
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    pub fn set_night_light(&mut self, settings: NightLightSettings) {
        let result = self.host.set_night_light(&settings).inspect_err(|err| {
            tracing::warn!(error = %err, "kylver-settings Night Light update failed");
        });
        self.record_display_update(result, |displays, updated| displays.night_light = updated);
    }

    pub fn set_gpu_config(&mut self, config: kylver_tokens::GpuConfig) {
        let result = self.host.set_gpu_config(config).inspect_err(|err| {
            tracing::warn!(error = %err, "kylver-settings GPU config update failed");
        });
        self.record_display_update(result, |displays, updated| displays.gpu_config = updated);
    }
}

fn prune_settled_hdr_outputs(
    pending: &mut DisplayRevertPending,
    active_hdr: &BTreeSet<String>,
    prev_compositor: &BTreeSet<String>,
    refreshed: &[OutputSummary],
) -> bool {
    let mut changed = false;
    for name in prev_compositor.difference(active_hdr) {
        if pending.pre_hdr_local_revert_outputs.remove(name) {
            changed = true;
        }
        if let (Some(live), Some(base)) = (
            refreshed.iter().find(|o| o.name == *name),
            pending
                .previous_outputs
                .iter_mut()
                .find(|b| b.name == *name),
        ) {
            if !non_hdr_editable_differs(live, base) {
                if *base != *live {
                    *base = live.clone();
                    changed = true;
                }
            } else if base.hdr_enabled != live.hdr_enabled {
                base.hdr_enabled = live.hdr_enabled;
                changed = true;
            }
        }
    }
    changed
}

fn hotplug_rolled_back(
    settled: &BTreeSet<String>,
    prev_live: &[OutputSummary],
    live: &[OutputSummary],
) -> bool {
    let identities = |outputs: &[OutputSummary]| -> BTreeSet<[String; 4]> {
        outputs
            .iter()
            .map(|o| [&o.name, &o.make, &o.model, &o.serial].map(String::clone))
            .collect()
    };
    // A failed IPC poll also yields an empty list.
    !settled.is_empty()
        && !live.is_empty()
        && identities(prev_live) != identities(live)
        && !live
            .iter()
            .any(|o| settled.contains(&o.name) && o.hdr_enabled)
}

fn sync_pending_countdown(pending: &mut DisplayRevertPending, max_hdr_secs: Option<u8>) -> bool {
    let Some(max_secs) = max_hdr_secs else {
        return false;
    };
    if !pending.has_local_non_hdr_changes {
        if pending.remaining_secs != max_secs {
            pending.remaining_secs = max_secs;
            pending.last_tick = Instant::now();
            return true;
        }
        return false;
    }
    if max_secs > pending.remaining_secs {
        pending.remaining_secs = max_secs;
        pending.last_tick = Instant::now();
        return true;
    }
    false
}

fn recompute_local_non_hdr_flag(
    pending: &mut DisplayRevertPending,
    refreshed: &[OutputSummary],
) -> bool {
    let any_non_compositor_diff = refreshed.iter().any(|out| {
        !pending.compositor_hdr_outputs.contains(&out.name)
            && pending
                .previous_outputs
                .iter()
                .find(|base| base.name == out.name)
                .is_some_and(|base| editable_differs(out, base))
    });
    let next_local = pending.has_local_non_hdr_changes
        && (!pending.pre_hdr_local_revert_outputs.is_empty() || any_non_compositor_diff);
    let changed = pending.has_local_non_hdr_changes != next_local;
    pending.has_local_non_hdr_changes = next_local;
    changed
}

fn remaining_changed_outputs(
    live_outputs: &[OutputSummary],
    previous_outputs: &[OutputSummary],
) -> Vec<String> {
    live_outputs
        .iter()
        .filter(|live| {
            previous_outputs
                .iter()
                .find(|base| base.name == live.name)
                .is_some_and(|base| editable_differs(live, base))
        })
        .map(|live| live.name.clone())
        .collect()
}

fn compute_pre_hdr_local_outputs(
    compositor_hdr_outputs: &BTreeSet<String>,
    staged: &[OutputSummary],
    previous_outputs: &[OutputSummary],
) -> BTreeSet<String> {
    compositor_hdr_outputs
        .iter()
        .filter(|name| {
            staged
                .iter()
                .find(|out| out.name == **name)
                .zip(previous_outputs.iter().find(|base| base.name == **name))
                .is_some_and(|(s, b)| non_hdr_editable_differs(s, b))
        })
        .cloned()
        .collect()
}
