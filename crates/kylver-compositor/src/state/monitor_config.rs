// SPDX-License-Identifier: MIT

//! Monitor configuration validation, `monitors.toml` persistence, pending hardware output change
//! queuing, per-output 15-second HDR revert confirmations, and VRR/HDR state updates on
//! [`KylverState`].

use std::time::{Duration, Instant};

use kylver_core::OutputId;
use kylver_protocol::ipc::{HdrPopoverStateSnapshot, HdrRevertPendingSnapshot, OutputSummary};
use kylver_tokens::hdr::builtin_hdr_presets;
use tracing::warn;

use crate::{
    color_management::edid_calibration_from_summary,
    monitors::{
        PendingOutputChange, SavedMonitorConfig, TearingPolicy, VrrMode, logical_output_size,
        reflow::{LogicalOutputRect, resolve_reflow_positions},
    },
};

use super::KylverState;

/// Compositor-authoritative confirmation timeout after toggling HDR from OFF to ON.
pub const DISPLAY_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(15);

/// Optional backend callback recomputing effective `hdr_capable` for an output given its
/// [`OutputSummary`] and persisted `force_hdr_capable` override.
pub type HdrCapabilityResolver = Box<dyn Fn(OutputId, &OutputSummary, bool) -> bool>;

/// Active per-output 15-second revert guard armed strictly on `prev_hdr == false && next_hdr == true`.
#[derive(Clone, Debug)]
pub struct PendingDisplayConfirmation {
    /// Connector name awaiting confirmation.
    pub output_name: String,
    /// Original confirmed configuration restored on revert/timeout (preserved across re-applies).
    pub previous: SavedMonitorConfig,
    /// Monotonic deadline when the output automatically reverts to `previous` (or safe SDR).
    pub deadline: Instant,
    /// Last integer seconds countdown broadcast to shell v7 (`15..=1`).
    pub last_broadcast_secs: u8,
    /// Whether popover auto-open was suppressed (e.g. `kylver-settings` displays its own banner).
    pub suppress_popover: bool,
}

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

pub(super) fn pending_change_from_summary(updated: &OutputSummary) -> PendingOutputChange {
    PendingOutputChange {
        name: updated.name.clone(),
        width: updated.width,
        height: updated.height,
        refresh_mhz: updated.refresh_mhz,
        scale_120: updated.scale_120,
        transform: updated.transform,
        x: updated.x,
        y: updated.y,
        enabled: updated.enabled,
        mirror_of: updated.mirror_of.clone(),
        vrr: updated.vrr,
        tearing: updated.tearing,
        hdr: updated.hdr_enabled,
    }
}

fn saved_from_summary(summary: &OutputSummary, hdr: bool) -> SavedMonitorConfig {
    SavedMonitorConfig {
        name: summary.name.clone(),
        id: None,
        width: Some(summary.width),
        height: Some(summary.height),
        refresh_mhz: Some(summary.refresh_mhz),
        scale_120: Some(summary.scale_120),
        transform: Some(summary.transform),
        x: Some(summary.x),
        y: Some(summary.y),
        mirror_of: summary.mirror_of.clone(),
        enabled: Some(summary.enabled),
        serial: (!summary.serial.trim().is_empty()).then(|| summary.serial.clone()),
        tearing: summary.tearing,
        vrr: summary.vrr,
        hdr,
    }
}

fn apply_saved_onto_summary(base: &OutputSummary, saved: &SavedMonitorConfig) -> OutputSummary {
    let mut next = base.clone();
    if let Some(w) = saved.width {
        next.width = w;
    }
    if let Some(h) = saved.height {
        next.height = h;
    }
    if let Some(hz) = saved.refresh_mhz {
        next.refresh_mhz = hz;
    }
    if let Some(s) = saved.scale_120 {
        next.scale_120 = s;
    }
    if let Some(t) = saved.transform {
        next.transform = t;
    }
    if let Some(x) = saved.x {
        next.x = x;
    }
    if let Some(y) = saved.y {
        next.y = y;
    }
    if let Some(en) = saved.enabled {
        next.enabled = en;
    }
    next.mirror_of.clone_from(&saved.mirror_of);
    next.vrr = saved.vrr;
    next.tearing = saved.tearing;
    next.hdr_enabled = saved.hdr;
    if !next.hdr_enabled {
        next.hdr_active = false;
    }
    if !next.enabled || next.vrr == VrrMode::Off || !next.vrr_capable {
        next.vrr_active = false;
    }
    next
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

    pub(super) fn persist_confirmed_monitor(
        &mut self,
        updated: &OutputSummary,
        confirmed_hdr: bool,
    ) {
        let saved = saved_from_summary(updated, confirmed_hdr);
        if let Err(err) = self.monitor_store.upsert_and_save(saved) {
            warn!(error = %err, "failed to persist monitors.toml");
        }
    }

    pub(super) fn queue_pending_output_change(
        &mut self,
        target_id: OutputId,
        updated: &OutputSummary,
    ) {
        if let Some(managed) = self.outputs.get_mut(target_id) {
            managed.pending_change = Some(pending_change_from_summary(updated));
        }
    }

    /// Applies a `MonitorCommand::Set` update (without HDR changes) to any connected output.
    ///
    /// # Errors
    /// Returns an error string if validation fails.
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

    /// Applies a `MonitorCommand::Set` update including binary `hdr`, `confirm`, and
    /// `suppress_confirm_popover` semantics.
    ///
    /// # Errors
    /// Returns an error if the connector is unknown, parameters are invalid, HDR is requested on a
    /// disabled or non-HDR-capable output, or the backend `OutputConfigValidator` rejects the plan.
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
                self.queue_hdr_revert_event(next.name.clone(), 0, err.clone());
            }
            return Err(err);
        }

        let prev_hdr = prev.hdr_enabled;
        let updated = self.reconfigure_output(target_id, next)?;
        self.queue_pending_output_change(target_id, &updated);

        let now = Instant::now();
        let confirmed_hdr = self.reconcile_display_confirmation(
            target_id,
            &prev,
            prev_hdr,
            &updated,
            confirm,
            suppress_confirm_popover,
            &policy_update,
            now,
        );
        self.persist_confirmed_monitor(&updated, confirmed_hdr);

        if prev_hdr != updated.hdr_enabled {
            self.set_output_hdr_active(target_id, updated.hdr_enabled);
            self.notify_color_management_output_changed(target_id);
            self.hdr_state_dirty_for_popover = true;
        }
        if let Some(old_rect) = old_rect
            && x.is_none()
            && y.is_none()
        {
            self.reflow_neighbours(target_id, old_rect, &updated);
        }
        Ok(updated)
    }

    /// Moves the other independent outputs that lay past `target_id`'s old right or bottom edge
    /// by its logical size change, so a monitor that sat flush against it stays flush (a scale,
    /// mode or rotation change otherwise resizes it from its top-left corner and leaves a gap).
    fn reflow_neighbours(
        &mut self,
        target_id: OutputId,
        old_rect: LogicalOutputRect,
        updated: &OutputSummary,
    ) {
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
        for (id, info) in moves {
            match self.reconfigure_output(id, info) {
                Ok(moved) => {
                    self.queue_pending_output_change(id, &moved);
                    let confirmed_hdr =
                        moved.hdr_enabled && !self.pending_display_confirmations.contains_key(&id);
                    self.persist_confirmed_monitor(&moved, confirmed_hdr);
                }
                Err(err) => {
                    warn!(output = ?id, error = %err, "failed to reflow neighbouring monitor")
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "reconciles confirmation guard transitions directly from apply_monitor_set_with_hdr"
    )]
    pub(super) fn reconcile_display_confirmation(
        &mut self,
        target_id: OutputId,
        prev: &OutputSummary,
        prev_hdr: bool,
        updated: &OutputSummary,
        confirm: bool,
        suppress_popover: bool,
        policy: &MonitorPolicyUpdate,
        now: Instant,
    ) -> bool {
        if !prev_hdr && updated.hdr_enabled && !confirm {
            let secs = DISPLAY_CONFIRMATION_TIMEOUT.as_secs() as u8;
            let deadline = now + DISPLAY_CONFIRMATION_TIMEOUT;
            let serial = (!prev.serial.trim().is_empty()).then_some(prev.serial.as_str());
            let mut prev_saved = self
                .monitor_store
                .get_for_output(&prev.name, serial)
                .cloned()
                .unwrap_or_else(|| saved_from_summary(prev, false));
            // Always force `hdr = false` on revert target so a stale `monitors.toml` cannot
            // revert an unconfirmed HDR toggle back to HDR.
            prev_saved.hdr = false;

            let entry = self
                .pending_display_confirmations
                .entry(target_id)
                .or_insert_with(|| PendingDisplayConfirmation {
                    output_name: updated.name.clone(),
                    previous: prev_saved,
                    deadline,
                    last_broadcast_secs: secs,
                    suppress_popover,
                });
            entry.output_name.clone_from(&updated.name);
            entry.deadline = deadline;
            entry.last_broadcast_secs = secs;
            entry.suppress_popover = suppress_popover;

            self.queue_hdr_revert_event(updated.name.clone(), secs, String::new());
            if !suppress_popover && self.shell.is_connected() {
                self.queue_hdr_popover_command("open", None, updated.name.clone());
            }
            return false;
        }

        if policy.hdr == Some(false) {
            if self
                .pending_display_confirmations
                .remove(&target_id)
                .is_some()
            {
                self.queue_hdr_revert_event(updated.name.clone(), 0, String::new());
            }
            return false;
        }

        if policy.enabled == Some(false) {
            if self
                .pending_display_confirmations
                .remove(&target_id)
                .is_some()
            {
                self.queue_hdr_revert_event(updated.name.clone(), 0, String::new());
                return false;
            }
            let serial = (!updated.serial.trim().is_empty()).then_some(updated.serial.as_str());
            return self
                .monitor_store
                .get_for_output(&updated.name, serial)
                .is_some_and(|cfg| cfg.hdr);
        }

        if confirm && updated.hdr_enabled {
            if self
                .pending_display_confirmations
                .remove(&target_id)
                .is_some()
            {
                self.queue_hdr_revert_event(updated.name.clone(), 0, String::new());
            }
            return true;
        }

        // Preserve confirmed `monitors.toml` HDR bit if a non-HDR edit occurs mid-countdown.
        if self.pending_display_confirmations.contains_key(&target_id) {
            return false;
        }
        updated.hdr_enabled
    }

    /// Toggles binary HDR on `name` via [`Self::apply_monitor_set_with_hdr`].
    ///
    /// # Errors
    /// Returns an error if the output is unknown, disabled, non-HDR-capable, or rejected by the
    /// backend validator.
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

    /// Confirms a pending 15-second HDR display confirmation on `name`, persisting `hdr = true`
    /// to `monitors.toml`.
    ///
    /// # Errors
    /// Returns an error if `name` is unknown or has no pending confirmation.
    pub fn confirm_output_hdr(&mut self, name: &str) -> Result<OutputSummary, String> {
        let target_id = self.resolve_monitor_set_target(name)?;
        let Some(conf) = self.pending_display_confirmations.remove(&target_id) else {
            return Err(format!(
                "no pending HDR confirmation for monitor `{}`",
                name.trim()
            ));
        };
        let updated = self
            .outputs
            .get(target_id)
            .map(|m| m.info.clone())
            .ok_or_else(|| format!("unknown monitor `{}`", conf.output_name))?;
        self.persist_confirmed_monitor(&updated, updated.hdr_enabled);
        self.queue_hdr_revert_event(updated.name.clone(), 0, String::new());
        self.hdr_state_dirty_for_popover = true;
        self.push_shell_state_snapshot();
        Ok(updated)
    }

    /// Immediately reverts a pending 15-second HDR display confirmation on `name` (bypassing
    /// `OutputConfigValidator`, falling back to independent SDR if restoring `previous` fails).
    ///
    /// # Errors
    /// Returns an error if `name` is unknown or has no pending confirmation.
    pub fn revert_output_hdr(&mut self, name: &str) -> Result<OutputSummary, String> {
        let target_id = self.resolve_monitor_set_target(name)?;
        let Some(conf) = self.pending_display_confirmations.remove(&target_id) else {
            return Err(format!(
                "no pending HDR confirmation for monitor `{}`",
                name.trim()
            ));
        };
        self.apply_safety_revert(target_id, conf)
    }

    fn apply_safety_revert(
        &mut self,
        target_id: OutputId,
        conf: PendingDisplayConfirmation,
    ) -> Result<OutputSummary, String> {
        let current = self
            .outputs
            .get(target_id)
            .map(|m| m.info.clone())
            .ok_or_else(|| format!("unknown monitor `{}`", conf.output_name))?;
        let candidate = apply_saved_onto_summary(&current, &conf.previous);

        // Safety revert strictly bypasses `OutputConfigValidator` and falls back to enabled
        // independent SDR if restoring `previous.enabled == Some(false)` or `mirror_of` would fail.
        let updated = match self.reconfigure_output(target_id, candidate.clone()) {
            Ok(out) => out,
            Err(err) => {
                warn!(
                    output = %conf.output_name,
                    error = %err,
                    "HDR safety revert target invalid; falling back to enabled independent SDR"
                );
                let mut safe = candidate;
                safe.enabled = true;
                safe.mirror_of = None;
                safe.hdr_enabled = false;
                safe.hdr_active = false;
                self.reconfigure_output(target_id, safe)?
            }
        };

        self.queue_pending_output_change(target_id, &updated);
        self.persist_confirmed_monitor(&updated, updated.hdr_enabled);
        self.set_output_hdr_active(target_id, updated.hdr_enabled);
        self.notify_color_management_output_changed(target_id);
        self.queue_hdr_revert_event(updated.name.clone(), 0, String::new());
        self.hdr_state_dirty_for_popover = true;
        Ok(updated)
    }

    /// Ticks all active 15-second HDR display confirmation guards, emitting 1 Hz countdown events
    /// and reverting expired outputs automatically.
    pub fn tick_display_confirmations(&mut self, now: Instant) -> Vec<(OutputId, String)> {
        let ids: Vec<OutputId> = self.pending_display_confirmations.keys().copied().collect();
        let mut expired = Vec::new();
        for id in ids {
            let Some(conf) = self.pending_display_confirmations.get_mut(&id) else {
                continue;
            };
            if now >= conf.deadline {
                expired.push(id);
                continue;
            }
            let remaining = remaining_secs_ceil(conf.deadline, now);
            if remaining != conf.last_broadcast_secs {
                conf.last_broadcast_secs = remaining;
                let out_name = conf.output_name.clone();
                self.queue_hdr_revert_event(out_name, remaining, String::new());
                self.hdr_state_dirty_for_popover = true;
                self.push_shell_state_snapshot();
            }
        }
        let mut reverted = Vec::new();
        for id in expired {
            if let Some(conf) = self.pending_display_confirmations.remove(&id) {
                let name = conf.output_name.clone();
                let _ = self.apply_safety_revert(id, conf);
                reverted.push((id, name));
            }
        }
        reverted
    }

    /// Polls compositor HDR runtime events: 15-second confirmation countdowns/reverts, debounced
    /// `hdr.toml` writes, and `kylver_shell_v1` v7 revert/popover/snapshot broadcasts.
    pub fn poll_hdr_runtime_events(&mut self) {
        let now = Instant::now();
        let _ = self.tick_display_confirmations(now);
        let _ = self.hdr_store.poll_debounced_write(now);
        self.flush_hdr_popover_runtime_events();
    }

    /// Reverts all unconfirmed HDR outputs synchronously (called during compositor shutdown).
    pub fn revert_all_pending_display_confirmations(&mut self) {
        let pending: Vec<(OutputId, PendingDisplayConfirmation)> =
            self.pending_display_confirmations.drain().collect();
        for (id, conf) in pending {
            let _ = self.apply_safety_revert(id, conf);
        }
    }

    /// Runs unified HDR shutdown cleanup across all backends: reverts unconfirmed HDR outputs
    /// and synchronously flushes any pending debounced `hdr.toml` write.
    pub fn shutdown_hdr_state(&mut self) {
        self.revert_all_pending_display_confirmations();
        if let Err(err) = self.hdr_store.flush_pending_write() {
            warn!(error = %err, "failed to flush pending hdr.toml write during shutdown");
        }
    }

    /// Installs or clears the optional backend HDR capability resolver (e.g. DRM/EDID
    /// `hdr_caps.is_hdr_capable() || force_hdr_capable` recomputation wired by WI-3B).
    pub fn set_hdr_capability_resolver(&mut self, resolver: Option<HdrCapabilityResolver>) {
        self.hdr_capability_resolver = resolver;
    }

    /// Snapshots each connected output's current persisted `force_hdr_capable` flag prior to a
    /// `hdr.toml` mutation or reload so unseeded `true -> false` transitions tear down HDR.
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

    /// Recomputes effective `hdr_capable` for `id` after a `force_hdr_capable` change or
    /// `hdr.toml` reload, tearing down HDR immediately if capability is lost.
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
        let prev_tracked = self.last_force_hdr_capable.insert(id, force);
        let prev_force = prev_force_hint.or(prev_tracked).unwrap_or(false);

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

    /// Recomputes effective `hdr_capable` for every connected output, using optional pre-reload
    /// `prev_force_hints` captured via [`Self::capture_force_hdr_capable_flags`].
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

    /// Updates `hdr_capable` for `id`, tearing down HDR immediately if capability is lost while
    /// `hdr_enabled` is `true` (e.g. EDID swap or `force_hdr_capable` toggled `true -> false`).
    pub fn set_output_hdr_capable(&mut self, id: OutputId, capable: bool) -> bool {
        let Some((name, was_capable, was_enabled, summary_snapshot)) =
            self.outputs.get(id).map(|m| {
                (
                    m.info.name.clone(),
                    m.info.hdr_capable,
                    m.info.hdr_enabled,
                    m.info.clone(),
                )
            })
        else {
            return false;
        };
        if was_capable == capable {
            return false;
        }
        if let Some(managed) = self.outputs.get_mut(id) {
            managed.info.hdr_capable = capable;
        }
        if !capable && was_enabled {
            let mut next = summary_snapshot;
            next.hdr_capable = false;
            next.hdr_enabled = false;
            next.hdr_active = false;
            if let Ok(updated) = self.reconfigure_output(id, next) {
                self.queue_pending_output_change(id, &updated);
                self.persist_confirmed_monitor(&updated, false);
            }
            if self.pending_display_confirmations.remove(&id).is_some() {
                self.queue_hdr_revert_event(name, 0, String::new());
            }
            self.set_output_hdr_active(id, false);
            self.notify_color_management_output_changed(id);
            self.hdr_state_dirty_for_popover = true;
        } else {
            self.push_shell_state_snapshot();
        }
        true
    }

    /// Prunes any pending display confirmation on `id`, clearing unconfirmed `hdr_enabled`.
    pub(super) fn prune_pending_confirmation_for(&mut self, id: OutputId, output_name: &str) {
        if self.pending_display_confirmations.remove(&id).is_some() {
            if let Some(managed) = self.outputs.get_mut(id) {
                managed.info.hdr_enabled = false;
                managed.info.hdr_active = false;
            }
            self.queue_hdr_revert_event(output_name.to_owned(), 0, String::new());
            self.hdr_state_dirty_for_popover = true;
        }
    }

    /// Returns remaining confirmation countdown seconds on `output_id`, if pending.
    #[must_use]
    pub fn hdr_revert_remaining_secs(&self, output_id: OutputId, now: Instant) -> Option<u8> {
        let conf = self.pending_display_confirmations.get(&output_id)?;
        Some(remaining_secs_ceil(conf.deadline, now))
    }

    /// Queues a `hdr_revert_pending(output_name, remaining_secs, error_message)` event for shell v7.
    pub(crate) fn queue_hdr_revert_event(
        &mut self,
        output_name: String,
        remaining_secs: u8,
        error_message: String,
    ) {
        let truncated = crate::hdr_store::truncate_utf8(&error_message, 1024).to_owned();
        self.pending_hdr_revert_events
            .push((output_name, remaining_secs, truncated));
    }

    /// Drains queued `hdr_revert_pending` events (for `kylver_shell_v1` v7 forwarding).
    pub fn drain_hdr_revert_events(&mut self) -> Vec<(String, u8, String)> {
        std::mem::take(&mut self.pending_hdr_revert_events)
    }

    /// Queues a `hdr_popover_command(action, window_id, output_name)` event for shell v7.
    pub(crate) fn queue_hdr_popover_command(
        &mut self,
        action: &str,
        window_id: Option<u64>,
        output_name: String,
    ) {
        self.pending_hdr_popover_commands
            .push((action.to_owned(), window_id, output_name));
    }

    /// Drains queued `hdr_popover_command` events (for `kylver_shell_v1` v7 forwarding).
    pub fn drain_hdr_popover_commands(&mut self) -> Vec<(String, Option<u64>, String)> {
        std::mem::take(&mut self.pending_hdr_popover_commands)
    }

    /// Builds a complete [`HdrPopoverStateSnapshot`] for `(target_window_id, output_name)`.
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

        let now = Instant::now();
        let revert_pending = self
            .hdr_revert_remaining_secs(output.id, now)
            .map(|remaining_secs| HdrRevertPendingSnapshot {
                output_name: output.info.name.clone(),
                remaining_secs,
                error_message: None,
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

    /// Updates the read-only hardware VRR capability (`vrr_capable`) and live CRTC `VRR_ENABLED`
    /// status (`vrr_active`) reported for `output_id` in [`OutputSummary`] snapshots.
    ///
    /// Returns `true` if either field changed.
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

    /// Consumes a queued live output reconfiguration request for the active backend.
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

fn remaining_secs_ceil(deadline: Instant, now: Instant) -> u8 {
    let rem = deadline.saturating_duration_since(now);
    let secs = rem.as_secs() + u64::from(rem.subsec_nanos() > 0);
    secs.min(u64::from(u8::MAX)) as u8
}

#[cfg(test)]
mod hdr_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;
    use tempfile::TempDir;

    use super::*;
    use crate::monitors::MonitorConfigStore;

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
        assert!(state.pending_display_confirmations.contains_key(&out1));
        assert!(
            !MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"))
                .get("DP-1")
                .expect("saved")
                .hdr,
            "monitors.toml must stay false until confirmed"
        );

        // Re-applying scale mid-countdown preserves original confirmed `previous` config.
        let orig_prev = state.pending_display_confirmations[&out1].previous.clone();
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
        assert_eq!(
            state.pending_display_confirmations[&out1].previous,
            orig_prev
        );

        // Revert MUST succeed even when validator rejects everything (e.g. inactive VT).
        reject_next.store(true, Ordering::SeqCst);
        let reverted = state
            .revert_output_hdr("DP-1")
            .expect("revert bypasses validator");
        assert!(!reverted.hdr_enabled);
        assert!(!state.pending_display_confirmations.contains_key(&out1));

        // Expiry automatically reverts to SDR and persists hdr = false.
        reject_next.store(false, Ordering::SeqCst);
        let _ = state
            .set_output_hdr_enabled("DP-1", true)
            .expect("re-enable");
        let past_deadline =
            state.pending_display_confirmations[&out1].deadline + Duration::from_secs(1);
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
        let mut dp2_off = state.outputs.get(out2).expect("out2").info.clone();
        dp2_off.enabled = false;
        state
            .reconfigure_output(out2, dp2_off)
            .expect("disable dp2");
        let _ = state.set_output_hdr_enabled("DP-1", true).expect("arm hdr");
        state
            .pending_display_confirmations
            .get_mut(&out1)
            .expect("conf")
            .previous
            .enabled = Some(false);

        let reverted = state
            .revert_output_hdr("DP-1")
            .expect("safe fallback revert");
        assert!(reverted.enabled, "must stay enabled in independent SDR");
        assert!(reverted.mirror_of.is_none());
        assert!(!reverted.hdr_enabled);
    }

    #[test]
    fn capability_loss_and_mid_countdown_disable_prune_confirmations() {
        let (_tmp, _d, mut state, out1, out2) = make_state_with_pair();
        let _ = state.set_output_hdr_enabled("DP-1", true).expect("arm");
        assert!(state.set_output_hdr_capable(out1, false));
        assert!(!state.outputs.get(out1).expect("out1").info.hdr_enabled);
        assert!(state.pending_display_confirmations.is_empty());

        let _ = state.set_output_hdr_enabled("DP-2", true).expect("arm dp2");
        let mut dp2_off = state.outputs.get(out2).expect("out2").info.clone();
        dp2_off.enabled = false;
        state
            .reconfigure_output(out2, dp2_off)
            .expect("disable dp2");
        assert!(!state.pending_display_confirmations.contains_key(&out2));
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
            !state.pending_display_confirmations[&out1].previous.hdr,
            "revert target must always force hdr = false"
        );
        let reverted = state.revert_output_hdr("DP-1").expect("revert dp1");
        assert!(!reverted.hdr_enabled);
    }

    #[test]
    fn unseeded_force_hdr_capable_true_to_false_tears_down_hdr_and_removal_clears_cache() {
        let (tmp, _d, mut state, out1, _out2) = make_state_with_pair();
        let hdr_path = tmp.path().join("hdr.toml");
        std::fs::write(
            &hdr_path,
            "[[outputs]]\nname = \"DP-1\"\nforce_hdr_capable = true\n",
        )
        .expect("write initial hdr.toml");
        state.hdr_store = crate::hdr_store::HdrConfigStore::load_from_path(&hdr_path);
        // Intentionally leave `last_force_hdr_capable` empty (simulating fresh startup).
        assert!(state.last_force_hdr_capable.is_empty());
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
        assert!(state.pending_display_confirmations.is_empty());
        assert_eq!(
            state.last_force_hdr_capable.get(&out1).copied(),
            Some(false)
        );

        let _ = state.remove_output(out1);
        assert!(!state.last_force_hdr_capable.contains_key(&out1));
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
        assert!(state.pending_display_confirmations.contains_key(&out1));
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
        assert!(!state.pending_display_confirmations.contains_key(&out1));
        assert!(
            state
                .monitor_store
                .get_for_output("DP-1", None)
                .is_some_and(|c| !c.hdr),
            "unconfirmed hdr must not persist as hdr=true on disable"
        );
    }
}
