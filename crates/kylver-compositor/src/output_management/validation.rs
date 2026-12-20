// SPDX-License-Identifier: MIT

//! Resolve a complete configuration before touching compositor or backend state.
use super::{
    AdaptiveSyncState, ConfigError, ConfiguredHead, HeadConfigEdits, KylverState, ModeSpec,
    OutputRegistry, OutputSummary, PendingConfiguration, PendingOutputChange, PlannedHeadUpdate,
    RequestedMode, effective_modes, wl_transform_to_quarter_turns,
};
use kylver_protocol::ipc::OutputModeSummary;
use std::collections::BTreeSet;

pub(super) enum ValidationError {
    Cancelled,
    ProtocolError(ConfigError, String),
    Failed(String),
}

pub(super) fn validate_configuration(
    state: &KylverState,
    config: &PendingConfiguration,
) -> Result<Vec<PlannedHeadUpdate>, ValidationError> {
    validate_heads(state, config)?;
    let disabled_names = disabled_connectors(&state.outputs, config);
    let mut planned = Vec::with_capacity(config.heads.len());
    for (&output_id, head_cfg) in &config.heads {
        let managed = state
            .outputs
            .get(output_id)
            .ok_or(ValidationError::Cancelled)?;
        let next = head_cfg
            .resolve(&managed.info, &disabled_names)
            .map_err(ValidationError::Failed)?;
        planned.push(PlannedHeadUpdate {
            output_id,
            pending_change: pending_change(&next),
            next_summary: next,
        });
    }
    validate_plan(state, &planned).map_err(ValidationError::Failed)?;
    Ok(planned)
}

fn validate_heads(
    state: &KylverState,
    config: &PendingConfiguration,
) -> Result<(), ValidationError> {
    if config.serial != state.output_management.serial {
        return Err(ValidationError::Cancelled);
    }

    if config.stale_head_error {
        return Err(ValidationError::Failed(
            "configuration referenced a finished or stale head".to_owned(),
        ));
    }

    // Spec: omitting any currently known head is a protocol error (`unconfigured_head`).
    for managed in state.outputs.iter() {
        if !config.heads.contains_key(&managed.id) {
            return Err(ValidationError::ProtocolError(
                ConfigError::UnconfiguredHead,
                format!(
                    "output `{}` was omitted from configuration",
                    managed.info.name
                ),
            ));
        }
    }

    if config.foreign_head_error {
        return Err(ValidationError::Failed(
            "configuration referenced a head belonging to another manager".to_owned(),
        ));
    }
    let enabled_count = config
        .heads
        .values()
        .filter(|head| matches!(head, ConfiguredHead::Enabled(_)))
        .count();
    if enabled_count == 0 {
        return Err(ValidationError::Failed(
            "cannot disable all outputs".to_owned(),
        ));
    }
    Ok(())
}

fn disabled_connectors(
    outputs: &OutputRegistry,
    config: &PendingConfiguration,
) -> BTreeSet<String> {
    // Determine connector names of outputs that will be disabled so any surviving mirrors
    // targeting them are cleared cleanly.
    config
        .heads
        .iter()
        .filter_map(|(&out_id, cfg)| {
            matches!(cfg, ConfiguredHead::Disabled)
                .then(|| outputs.get(out_id).map(|m| m.info.name.clone()))
                .flatten()
        })
        .collect()
}

impl ConfiguredHead {
    fn resolve(
        &self,
        info: &OutputSummary,
        disabled_names: &BTreeSet<String>,
    ) -> Result<OutputSummary, String> {
        let mut next = info.clone();
        match self {
            ConfiguredHead::Disabled => {
                next.enabled = false;
                next.mirror_of = None;
                next.vrr_active = false;
            }
            ConfiguredHead::Enabled(edits) => {
                next.enabled = true;
                if let Some(ref target) = next.mirror_of
                    && disabled_names.contains(target)
                {
                    next.mirror_of = None;
                }

                edits.apply_to(&mut next)?;
            }
        }
        Ok(next)
    }
}

impl HeadConfigEdits {
    fn apply_to(&self, next: &mut OutputSummary) -> Result<(), String> {
        if let Some(mode) = self.mode {
            mode.apply_to(next)?;
        }
        if let Some((x, y)) = self.position {
            next.x = x;
            next.y = y;
        }

        if let Some(wl_transform) = self.transform {
            let Some(turns) = wl_transform_to_quarter_turns(wl_transform) else {
                return Err(format!(
                    "transform {wl_transform:?} is not supported on `{}`",
                    next.name
                ));
            };
            next.transform = turns;
        }

        if let Some(scale_120) = self.scale_120 {
            next.scale_120 = scale_120;
        }

        if let Some(sync) = self.adaptive_sync {
            set_adaptive_sync(next, sync)?;
        }
        Ok(())
    }
}

fn set_adaptive_sync(
    next: &mut OutputSummary,
    adaptive_sync: AdaptiveSyncState,
) -> Result<(), String> {
    match adaptive_sync {
        AdaptiveSyncState::Enabled => {
            if !next.vrr_capable {
                return Err(format!("adaptive sync is not supported on `{}`", next.name));
            }
            next.vrr = crate::monitors::VrrMode::On;
        }
        AdaptiveSyncState::Disabled => {
            next.vrr = crate::monitors::VrrMode::Off;
            next.vrr_active = false;
        }
        _ => {
            return Err(format!(
                "unsupported adaptive sync state {adaptive_sync:?} on `{}`",
                next.name
            ));
        }
    }
    Ok(())
}

impl RequestedMode {
    fn apply_to(self, next: &mut OutputSummary) -> Result<(), String> {
        match self {
            RequestedMode::Listed(spec) => {
                let current = ModeSpec {
                    width: next.width.max(1),
                    height: next.height.max(1),
                    refresh_mhz: next.refresh_mhz.max(1_000),
                };
                let supported = effective_modes(next, current);
                if !supported.contains(&spec) {
                    return Err(format!(
                        "requested mode {}x{}@{}mHz is not available on `{}`",
                        spec.width, spec.height, spec.refresh_mhz, next.name
                    ));
                }
                next.width = spec.width;
                next.height = spec.height;
                next.refresh_mhz = spec.refresh_mhz;
            }
            RequestedMode::Custom {
                width,
                height,
                refresh_mhz,
            } => {
                let resolved_refresh = custom_refresh(next, width, height, refresh_mhz)?;
                next.width = width;
                next.height = height;
                next.refresh_mhz = resolved_refresh;
                let custom_summary = OutputModeSummary {
                    width,
                    height,
                    refresh_mhz: resolved_refresh,
                };
                if !next.available_modes.contains(&custom_summary) {
                    next.available_modes.push(custom_summary);
                }
            }
        }
        Ok(())
    }
}

fn custom_refresh(
    info: &OutputSummary,
    width: u32,
    height: u32,
    refresh_mhz: u32,
) -> Result<u32, String> {
    if width == 0 || height == 0 {
        return Err("custom mode dimensions must be positive".to_owned());
    }
    let resolved_refresh = if refresh_mhz == 0 {
        info.available_modes
            .iter()
            .filter(|m| m.width == width && m.height == height)
            .map(|m| m.refresh_mhz)
            .max()
            .unwrap_or_else(|| info.refresh_mhz.max(60_000))
    } else if refresh_mhz < 1_000 {
        return Err(format!(
            "custom mode refresh {refresh_mhz}mHz must be >= 1000mHz"
        ));
    } else {
        refresh_mhz
    };
    Ok(resolved_refresh)
}

fn pending_change(next: &OutputSummary) -> PendingOutputChange {
    PendingOutputChange {
        name: next.name.clone(),
        width: next.width,
        height: next.height,
        refresh_mhz: next.refresh_mhz,
        scale_120: next.scale_120,
        transform: next.transform,
        x: next.x,
        y: next.y,
        enabled: next.enabled,
        mirror_of: next.mirror_of.clone(),
        vrr: next.vrr,
        tearing: next.tearing,
        hdr: next.hdr_enabled,
    }
}

fn validate_plan(state: &KylverState, planned: &[PlannedHeadUpdate]) -> Result<(), String> {
    // Ensure at least one independent (enabled and non-mirrored) output remains.
    let independent_count = planned
        .iter()
        .filter(|p| p.next_summary.enabled && p.next_summary.mirror_of.is_none())
        .count();
    if independent_count == 0 {
        return Err("configuration leaves zero independent enabled outputs".to_owned());
    }

    if let Some(validator) = state.output_management.validator.as_ref() {
        let changes: Vec<PendingOutputChange> =
            planned.iter().map(|p| p.pending_change.clone()).collect();
        validator(&changes)?;
    }
    Ok(())
}
