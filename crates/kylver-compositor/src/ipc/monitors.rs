//! Monitor configuration and night light.

use kylver_protocol::ipc::{ControlResponse, MonitorCommand, NightLightCommand, OutputSummary};

use super::query_commands::snapshot;
use crate::state::KylverState;

pub(super) fn handle(state: &mut KylverState, command: MonitorCommand) -> ControlResponse {
    match command {
        MonitorCommand::List => snapshot("monitors", "monitors", &state.ordered_output_summaries()),
        MonitorCommand::Get { name } => monitor(state, name.as_deref()),
        MonitorCommand::Set {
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
            ..
        } => match state.apply_monitor_set(
            &name,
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
        ) {
            Ok(updated) => monitor_updated(updated),
            Err(err) => ControlResponse::err(err),
        },
        MonitorCommand::Confirm { .. } | MonitorCommand::Revert { .. } => {
            ControlResponse::err("HDR monitor confirmation is not yet implemented")
        }
    }
}

fn monitor(state: &KylverState, name: Option<&str>) -> ControlResponse {
    let outputs = state.ordered_output_summaries();
    let target = if let Some(requested) = name
        && !requested.trim().is_empty()
    {
        let trimmed = requested.trim();
        match outputs.into_iter().find(|out| out.name == trimmed) {
            Some(found) => found,
            None => {
                return ControlResponse::err(format!(
                    "unknown monitor `{trimmed}` (connected: {})",
                    state.outputs.connected_names().join(", ")
                ));
            }
        }
    } else {
        match outputs
            .iter()
            .find(|out| out.focused)
            .or_else(|| outputs.first())
            .cloned()
        {
            Some(found) => found,
            None => return ControlResponse::err("no connected monitors"),
        }
    };
    match serde_json::to_value(&target) {
        Ok(data) => ControlResponse::ok_data(target.name, data),
        Err(err) => ControlResponse::err(format!("failed to serialize monitor: {err}")),
    }
}

fn monitor_updated(updated: OutputSummary) -> ControlResponse {
    match serde_json::to_value(&updated) {
        Ok(data) => ControlResponse::ok_data(
            format!(
                "Monitor {} set to {}x{}@{:.2}Hz (scale {:.2}x, rot {}°, {}, vrr {}, tearing {})",
                updated.name,
                updated.width,
                updated.height,
                f64::from(updated.refresh_mhz) / 1000.0,
                f64::from(updated.scale_120) / 120.0,
                u16::from(updated.transform % 4) * 90,
                if updated.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                updated.vrr,
                updated.tearing.as_str(),
            ),
            data,
        ),
        Err(err) => ControlResponse::err(format!("failed to serialize monitor: {err}")),
    }
}

pub(super) fn night_light(state: &mut KylverState, command: NightLightCommand) -> ControlResponse {
    let is_get = matches!(command, NightLightCommand::Get);
    let snapshot = match state.apply_night_light_command(command) {
        Ok(snap) => snap,
        Err(err) => return ControlResponse::err(err),
    };
    let message = if is_get {
        "night-light".to_owned()
    } else if snapshot.enabled {
        format!(
            "Night Light enabled ({}K, mode: {})",
            snapshot.target_night_kelvin, snapshot.mode
        )
    } else {
        format!("Night Light disabled (mode: {})", snapshot.mode)
    };
    match serde_json::to_value(&snapshot) {
        Ok(data) => ControlResponse::ok_data(message, data),
        Err(err) => ControlResponse::err(format!("failed to serialize night-light status: {err}")),
    }
}
