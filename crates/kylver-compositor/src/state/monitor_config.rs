//! Monitor configuration validation, `monitors.toml` persistence, pending hardware output change
//! queuing, and VRR state updates on [`KylverState`].

use kylver_core::OutputId;
use kylver_protocol::ipc::OutputSummary;
use tracing::warn;

use crate::monitors::{
    PendingOutputChange, SavedMonitorConfig, TearingPolicy, VrrMode, logical_output_size,
    reflow::{LogicalOutputRect, reflow_after_resize},
};

use super::KylverState;

struct MonitorModeUpdate {
    width: Option<u32>,
    height: Option<u32>,
    refresh_mhz: Option<u32>,
    scale_120: Option<u32>,
    transform: Option<u8>,
    x: Option<i32>,
    y: Option<i32>,
}

struct MonitorPolicyUpdate {
    mirror_of: Option<String>,
    enabled: Option<bool>,
    vrr: Option<VrrMode>,
    tearing: Option<TearingPolicy>,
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

    fn apply_monitor_mode_fields(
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

    fn resolve_monitor_set_target(&self, name: &str) -> Result<OutputId, String> {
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

    fn apply_monitor_policy_fields(
        &self,
        next: &mut OutputSummary,
        policy: MonitorPolicyUpdate,
    ) -> Result<(), String> {
        Self::apply_monitor_mirror(next, policy.mirror_of)?;
        if let Some(en) = policy.enabled {
            next.enabled = en;
        }
        if let Some(vrr_mode) = policy.vrr {
            next.vrr = vrr_mode;
            if vrr_mode == VrrMode::Off || !next.vrr_capable {
                next.vrr_active = false;
            }
        }
        if !next.enabled {
            next.vrr_active = false;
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

    fn queue_and_persist_monitor_change(&mut self, target_id: OutputId, updated: &OutputSummary) {
        if let Some(managed) = self.outputs.get_mut(target_id) {
            managed.pending_change = Some(PendingOutputChange {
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
            });
        }

        let saved = SavedMonitorConfig {
            name: updated.name.clone(),
            width: Some(updated.width),
            height: Some(updated.height),
            refresh_mhz: Some(updated.refresh_mhz),
            scale_120: Some(updated.scale_120),
            transform: Some(updated.transform),
            x: Some(updated.x),
            y: Some(updated.y),
            mirror_of: updated.mirror_of.clone(),
            enabled: Some(updated.enabled),
            serial: (!updated.serial.trim().is_empty()).then(|| updated.serial.clone()),
            tearing: updated.tearing,
            vrr: updated.vrr,
        };
        if let Err(err) = self.monitor_store.upsert_and_save(saved) {
            warn!(error = %err, "failed to persist monitors.toml");
        }
    }

    /// Applies a `MonitorCommand::Set` update to any connected output (by connector `name`, or
    /// the focused/primary output when `name` is empty), persists it to
    /// `~/.config/kylver/monitors.toml`, updates Wayland/shell logical geometry, and queues a
    /// [`PendingOutputChange`] for the active hardware backend.
    ///
    /// # Errors
    /// Returns an error string if the target connector name is unknown, `mirror_of` is invalid or
    /// cyclic, `enabled == Some(false)` would disable the last active output, or parameters are
    /// out of range.
    #[expect(
        clippy::too_many_arguments,
        reason = "maps MonitorCommand::Set fields directly without intermediate wrapper boilerplate"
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
        let target_id = self.resolve_monitor_set_target(name)?;
        let mut next = self
            .outputs
            .get(target_id)
            .map(|out| out.info.clone())
            .ok_or_else(|| format!("unknown monitor `{}`", name.trim()))?;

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
        };
        self.apply_monitor_policy_fields(&mut next, policy_update)?;

        let old_rect = self
            .outputs
            .get(target_id)
            .map(|out| logical_rect(&out.info));
        let updated = self.reconfigure_output(target_id, next)?;
        self.queue_and_persist_monitor_change(target_id, &updated);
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
        let moves: Vec<(OutputId, OutputSummary)> = self
            .outputs
            .iter()
            .filter(|out| out.id != target_id && out.info.enabled && out.info.mirror_of.is_none())
            .filter_map(|out| {
                let (x, y) = reflow_after_resize(old_rect, new_size, (out.info.x, out.info.y))?;
                let mut info = out.info.clone();
                info.x = x;
                info.y = y;
                Some((out.id, info))
            })
            .collect();
        for (id, info) in moves {
            match self.reconfigure_output(id, info) {
                Ok(moved) => self.queue_and_persist_monitor_change(id, &moved),
                Err(err) => {
                    warn!(output = ?id, error = %err, "failed to reflow neighbouring monitor")
                }
            }
        }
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

fn logical_rect(info: &OutputSummary) -> LogicalOutputRect {
    LogicalOutputRect {
        x: info.x,
        y: info.y,
        size: logical_output_size(info.width, info.height, info.scale_120, info.transform),
    }
}
