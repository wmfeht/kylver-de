// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use kylver_core::display_transaction::HdrPopoverVerb;
use kylver_protocol::ipc::{
    ControlResponse, HdrCommand, HdrPresetTarget, MonitorCommand, NightLightCommand, OutputSummary,
};
use kylver_tokens::hdr::{builtin_hdr_presets, hdr_preset_by_slug};

use super::query_commands::snapshot;
use crate::{color_management::edid_calibration_from_summary, state::KylverState};

pub(super) fn handle(state: &mut KylverState, command: MonitorCommand) -> ControlResponse {
    match command {
        MonitorCommand::List => {
            snapshot("monitors", "monitors", &state.enriched_output_summaries())
        }
        MonitorCommand::Get { name } => monitor(state, name.as_deref()),
        MonitorCommand::Set { .. } => handle_set(state, command),
        MonitorCommand::Confirm { name } => match state.confirm_output_hdr(&name) {
            Ok(updated) => serialize_ok(format!("HDR confirmed on {}", updated.name), &updated),
            Err(err) => ControlResponse::err(err),
        },
        MonitorCommand::Revert { name } => match state.revert_output_hdr(&name) {
            Ok(updated) => serialize_ok(format!("HDR reverted on {}", updated.name), &updated),
            Err(err) => ControlResponse::err(err),
        },
        MonitorCommand::ApplyLayout { outputs } => match state.apply_monitor_layout(&outputs) {
            Ok(updated) => serialize_ok(format!("Updated {} monitor(s)", updated.len()), &updated),
            Err(err) => ControlResponse::err(err),
        },
    }
}

pub(super) fn set_gpu_config(
    state: &mut KylverState,
    config: kylver_tokens::GpuConfig,
) -> ControlResponse {
    match state.monitor_store.set_gpu_config_and_save(config) {
        Ok(saved) => {
            state.state_revision = state.state_revision.wrapping_add(1);
            serialize_ok("GPU configuration saved", &saved)
        }
        Err(err) => ControlResponse::err(format!("Failed to save GPU configuration: {err}")),
    }
}

fn handle_set(state: &mut KylverState, command: MonitorCommand) -> ControlResponse {
    let MonitorCommand::Set {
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
        hdr,
        confirm,
        suppress_confirm_popover,
    } = command
    else {
        return ControlResponse::err("expected MonitorCommand::Set");
    };
    let prev_hdr = state
        .outputs
        .output_by_name(name.trim())
        .or_else(|| {
            name.trim()
                .is_empty()
                .then(|| state.focused_output().or_else(|| state.primary_output()))
                .flatten()
        })
        .is_some_and(|m| m.info.hdr_enabled);
    match state.apply_monitor_set_with_hdr(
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
        hdr,
        confirm,
        suppress_confirm_popover,
    ) {
        Ok(updated) => monitor_updated(updated, prev_hdr, hdr, confirm),
        Err(err) => ControlResponse::err(err),
    }
}

fn monitor(state: &KylverState, name: Option<&str>) -> ControlResponse {
    let outputs = state.enriched_output_summaries();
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
    serialize_ok(target.name.clone(), &target)
}

fn monitor_updated(
    updated: OutputSummary,
    prev_hdr: bool,
    hdr_req: Option<bool>,
    confirm: bool,
) -> ControlResponse {
    let message = if !prev_hdr && hdr_req == Some(true) && updated.hdr_enabled && !confirm {
        format!(
            "HDR enabled temporarily on {} — confirm within 15s (kylverctl monitor confirm {})",
            updated.name, updated.name
        )
    } else {
        format!(
            "Monitor {} set to {}x{}@{:.2}Hz (scale {:.2}x, rot {}°, {}, vrr {}, tearing {}, hdr {})",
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
            if updated.hdr_enabled { "on" } else { "off" },
        )
    };
    serialize_ok(message, &updated)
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
    serialize_ok(message, &snapshot)
}

pub(super) fn hdr(state: &mut KylverState, command: HdrCommand) -> ControlResponse {
    use HdrCommand::*;
    match command {
        Status => hdr_status(state),
        Reload => hdr_reload(state),
        Popover { action, window_id } => hdr_popover(state, action, window_id),
        OutputGet { output } => hdr_output_get(state, &output),
        OutputSet { output, patch } => hdr_output_set(state, &output, &patch),
        DefaultsSet { sdr, hdr } => hdr_defaults_set(state, sdr.as_ref(), hdr.as_ref()),
        CaptureGet => serialize_ok("hdr-capture", state.hdr_store.capture()),
        CaptureSet { patch } => match state.hdr_store.update_capture(&patch) {
            Ok(cfg) => {
                state.invalidate_hdr_popover();
                serialize_ok("Updated HDR capture settings", &cfg)
            }
            Err(err) => ControlResponse::err(err),
        },
        WindowGet { window_id } => hdr_window_get(state, window_id),
        WindowSet {
            window_id,
            sdr,
            hdr,
        } => hdr_window_set(state, window_id, sdr.as_ref(), hdr.as_ref()),
        WindowSave {
            window_id,
            scope,
            label,
            output_scoped,
        } => hdr_window_save(state, window_id, scope, label.as_deref(), output_scoped),
        WindowReset {
            window_id,
            delete_saved,
        } => hdr_window_reset(state, window_id, delete_saved),
        RuleList => snapshot("hdr-rules", "rules", &state.hdr_store.window_rules()),
        RuleUpsert { rule } => match state.hdr_store.upsert_rule(rule) {
            Ok(saved) => {
                state.notify_all_hdr_state_changed();
                serialize_ok(format!("Saved HDR rule `{}`", saved.id), &saved)
            }
            Err(err) => ControlResponse::err(err),
        },
        RuleDelete { id } => match state.hdr_store.delete_rule(&id) {
            Ok(true) => {
                state.notify_all_hdr_state_changed();
                ControlResponse::ok(format!("Deleted HDR rule `{}`", id.trim()))
            }
            Ok(false) => ControlResponse::err(format!("unknown HDR rule `{}`", id.trim())),
            Err(err) => ControlResponse::err(err),
        },
        PresetList => snapshot("hdr-presets", "presets", &builtin_hdr_presets()),
        PresetApply { target, slug } => hdr_preset_apply(state, target, &slug),
        SimulateNested { enabled } => hdr_simulate_nested(state, enabled),
        other => super::calibration::handle_command(state, other)
            .unwrap_or_else(|| ControlResponse::err("unsupported HDR command")),
    }
}

fn hdr_simulate_nested(state: &mut KylverState, enabled: bool) -> ControlResponse {
    state.simulated_nested_hdr = enabled;
    state.notify_all_hdr_state_changed();
    let label = if enabled { "enabled" } else { "disabled" };
    serialize_ok(
        format!("Nested simulated HDR {label}"),
        &serde_json::json!({ "simulate_nested": enabled }),
    )
}

fn hdr_status(state: &KylverState) -> ControlResponse {
    let data = serde_json::json!({
        "capture": state.hdr_store.capture(),
        "defaults": state.hdr_store.defaults(),
        "outputs": state.enriched_output_summaries(),
        "output_configs": state.hdr_store.outputs(),
        "rules": state.hdr_store.window_rules(),
        "simulate_nested": state.simulated_nested_hdr,
    });
    ControlResponse::ok_data("hdr-status", data)
}

fn hdr_reload(state: &mut KylverState) -> ControlResponse {
    let prev_force = state.capture_force_hdr_capable_flags();
    match state.hdr_store.reload_force() {
        Ok(_) => {
            state.recompute_all_output_hdr_capabilities(Some(&prev_force));
            let _ = super::calibration::reload_all_calibration_luts(state);
            state.notify_all_hdr_state_changed();
            ControlResponse::ok("Reloaded hdr.toml")
        }
        Err(err) => ControlResponse::err(err),
    }
}

fn hdr_popover(
    state: &mut KylverState,
    action: kylver_protocol::ipc::HdrPopoverAction,
    window_id: Option<u64>,
) -> ControlResponse {
    let target_win = window_id
        .map(WindowId)
        .or_else(|| state.core.focused_window());
    let output_name = target_win
        .and_then(|wid| state.core.output_for_window(wid))
        .and_then(|oid| state.outputs.get(oid))
        .or_else(|| state.focused_output())
        .map(|m| m.info.name.clone())
        .unwrap_or_default();
    let verb = match action {
        kylver_protocol::ipc::HdrPopoverAction::Open => HdrPopoverVerb::Open,
        kylver_protocol::ipc::HdrPopoverAction::Toggle => HdrPopoverVerb::Toggle,
        kylver_protocol::ipc::HdrPopoverAction::Close => HdrPopoverVerb::Close,
    };
    state.queue_hdr_popover_command(verb, target_win, output_name.clone());
    ControlResponse::ok_data(
        format!("HDR popover {} requested", action.as_str()),
        serde_json::json!({
            "action": action.as_str(),
            "window_id": target_win.map(|w| w.0),
            "output_name": output_name,
        }),
    )
}

pub(super) fn resolve_target_output(
    state: &KylverState,
    output: &str,
) -> Result<(kylver_core::OutputId, OutputSummary), String> {
    let trimmed = output.trim();
    let managed = if trimmed.is_empty() {
        state.focused_output().or_else(|| state.primary_output())
    } else {
        state.outputs.output_by_name(trimmed)
    }
    .ok_or_else(|| format!("unknown monitor `{trimmed}`"))?;
    Ok((managed.id, managed.info.clone()))
}

fn hdr_output_get(state: &KylverState, output: &str) -> ControlResponse {
    let (_, info) = match resolve_target_output(state, output) {
        Ok(found) => found,
        Err(err) => return ControlResponse::err(err),
    };
    let serial = (!info.serial.trim().is_empty()).then_some(info.serial.as_str());
    let edid = edid_calibration_from_summary(&info);
    let config = state
        .hdr_store
        .output_config_for(&info.name, serial)
        .cloned()
        .unwrap_or_else(|| kylver_tokens::hdr::OutputHdrConfig {
            name: info.name.clone(),
            serial: serial.unwrap_or_default().to_owned(),
            ..kylver_tokens::hdr::OutputHdrConfig::default()
        });
    let calibration = state
        .hdr_store
        .effective_calibration(&info.name, serial, edid);
    serialize_ok(
        info.name,
        &serde_json::json!({
            "config": config,
            "calibration": calibration,
            "hdr_capable": info.hdr_capable,
            "hdr_enabled": info.hdr_enabled,
            "hdr_active": info.hdr_active,
        }),
    )
}

fn hdr_output_set(
    state: &mut KylverState,
    output: &str,
    patch: &kylver_tokens::hdr::OutputHdrPatch,
) -> ControlResponse {
    let (oid, info) = match resolve_target_output(state, output) {
        Ok(found) => found,
        Err(err) => return ControlResponse::err(err),
    };
    let serial = (!info.serial.trim().is_empty()).then_some(info.serial.as_str());
    let prev_force = state
        .hdr_store
        .output_config_for(&info.name, serial)
        .is_some_and(|c| c.force_hdr_capable);
    let updated = match state
        .hdr_store
        .upsert_output_patch(&info.name, serial, patch, false)
    {
        Ok(cfg) => cfg,
        Err(err) => return ControlResponse::err(err),
    };
    if prev_force != updated.force_hdr_capable {
        let _ = state.recompute_output_hdr_capability(oid, Some(prev_force));
    }
    if super::calibration::patch_touches_calibration_lut(patch) {
        let _ = super::calibration::reload_output_calibration_with_primaries(state, oid, &info);
    }
    state.notify_color_management_output_changed(oid);
    state.invalidate_hdr_popover();
    state.needs_redraw = true;
    state.push_shell_state_snapshot();
    serialize_ok(format!("Updated HDR config for {}", info.name), &updated)
}

fn hdr_defaults_set(
    state: &mut KylverState,
    sdr: Option<&kylver_tokens::hdr::SdrToHdrPatch>,
    hdr: Option<&kylver_tokens::hdr::HdrContentPatch>,
) -> ControlResponse {
    match state.hdr_store.update_defaults(sdr, hdr) {
        Ok(defaults) => {
            state.notify_all_hdr_state_changed();
            serialize_ok("Updated HDR defaults", &defaults)
        }
        Err(err) => ControlResponse::err(err),
    }
}

fn resolve_target_window(
    state: &KylverState,
    window_id: Option<u64>,
) -> Result<(WindowId, kylver_core::OutputId), String> {
    let wid = window_id
        .map(WindowId)
        .or_else(|| state.core.focused_window())
        .ok_or_else(|| "no target or focused window".to_owned())?;
    if !state.windows.contains_key(&wid) {
        return Err(format!("unknown window {}", wid.0));
    }
    let oid = state
        .core
        .output_for_window(wid)
        .or_else(|| state.focused_output().map(|m| m.id))
        .or_else(|| state.primary_output().map(|m| m.id))
        .ok_or_else(|| "no connected outputs".to_owned())?;
    Ok((wid, oid))
}

fn hdr_window_get(state: &KylverState, window_id: Option<u64>) -> ControlResponse {
    let (wid, oid) = match resolve_target_window(state, window_id) {
        Ok(pair) => pair,
        Err(err) => return ControlResponse::err(err),
    };
    let output_name = state.outputs.get(oid).map(|m| m.info.name.as_str());
    match state.build_hdr_popover_snapshot(Some(wid), output_name) {
        Some(snap) => serialize_ok("hdr-window", &snap),
        None => ControlResponse::err(format!("failed to resolve HDR state for window {}", wid.0)),
    }
}

fn hdr_window_set(
    state: &mut KylverState,
    window_id: Option<u64>,
    sdr: Option<&kylver_tokens::hdr::SdrToHdrPatch>,
    hdr: Option<&kylver_tokens::hdr::HdrContentPatch>,
) -> ControlResponse {
    let (wid, oid) = match resolve_target_window(state, window_id) {
        Ok(pair) => pair,
        Err(err) => return ControlResponse::err(err),
    };
    if let Err(err) = state.hdr_store.set_window_session_override(wid, sdr, hdr) {
        return ControlResponse::err(err);
    }
    state.notify_window_hdr_changed(wid);
    let output_name = state.outputs.get(oid).map(|m| m.info.name.as_str());
    match state.build_hdr_popover_snapshot(Some(wid), output_name) {
        Some(snap) => serialize_ok(format!("Updated HDR override for window {}", wid.0), &snap),
        None => ControlResponse::ok(format!("Updated HDR override for window {}", wid.0)),
    }
}

fn hdr_window_save(
    state: &mut KylverState,
    window_id: Option<u64>,
    scope: kylver_protocol::ipc::HdrSaveScope,
    label: Option<&str>,
    output_scoped: bool,
) -> ControlResponse {
    let (wid, oid) = match resolve_target_window(state, window_id) {
        Ok(pair) => pair,
        Err(err) => return ControlResponse::err(err),
    };
    let Some(lineage) = state.build_hdr_lineage_for_output(wid, oid) else {
        return ControlResponse::err("output disappeared");
    };
    let nodes = lineage.nodes();
    match state.hdr_store.save_window_hdr(
        &nodes,
        lineage.output_cfg.as_ref(),
        lineage.calibration,
        scope,
        label.unwrap_or(""),
        output_scoped,
    ) {
        Ok(outcome) => {
            state.notify_all_hdr_state_changed();
            serialize_ok(
                format!("Saved HDR {} rule `{}`", scope.as_str(), outcome.rule.id),
                &outcome.rule,
            )
        }
        Err(err) => ControlResponse::err(err),
    }
}

fn hdr_window_reset(
    state: &mut KylverState,
    window_id: Option<u64>,
    delete_saved: bool,
) -> ControlResponse {
    let (wid, oid) = match resolve_target_window(state, window_id) {
        Ok(pair) => pair,
        Err(err) => return ControlResponse::err(err),
    };
    let Some(lineage) = state.build_hdr_lineage_for_output(wid, oid) else {
        return ControlResponse::err("output disappeared");
    };
    let nodes = lineage.nodes();
    match state.hdr_store.reset_window_hdr(
        &nodes,
        lineage.output_cfg.as_ref(),
        lineage.calibration,
        delete_saved,
    ) {
        Ok(outcome) => {
            state.notify_all_hdr_state_changed();
            serialize_ok(
                format!("Reset HDR override for window {}", wid.0),
                &serde_json::json!({
                    "cleared_session": outcome.cleared_session,
                    "deleted_rule_id": outcome.deleted_rule.map(|r| r.id),
                }),
            )
        }
        Err(err) => ControlResponse::err(err),
    }
}

fn hdr_preset_apply(
    state: &mut KylverState,
    target: HdrPresetTarget,
    slug: &str,
) -> ControlResponse {
    let Some(preset) = hdr_preset_by_slug(slug.trim()) else {
        return ControlResponse::err(format!("unknown HDR preset `{}`", slug.trim()));
    };
    match target {
        HdrPresetTarget::Defaults => hdr_defaults_set(state, Some(&preset.sdr), Some(&preset.hdr)),
        HdrPresetTarget::Output { name } => {
            let patch = kylver_tokens::hdr::OutputHdrPatch {
                sdr_defaults: Some(preset.sdr.clone()),
                hdr_defaults: Some(preset.hdr.clone()),
                ..kylver_tokens::hdr::OutputHdrPatch::default()
            };
            hdr_output_set(state, &name, &patch)
        }
        HdrPresetTarget::Window { window_id } => {
            hdr_window_set(state, Some(window_id), Some(&preset.sdr), Some(&preset.hdr))
        }
    }
}

pub(super) fn serialize_ok<T: serde::Serialize>(
    message: impl Into<String>,
    value: &T,
) -> ControlResponse {
    match serde_json::to_value(value) {
        Ok(data) => ControlResponse::ok_data(message, data),
        Err(err) => ControlResponse::err(format!("failed to serialize response: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::Size;
    use kylver_protocol::ipc::{HdrPopoverAction, HdrSaveScope};
    use kylver_tokens::hdr::{
        CaptureHdrPatch, MatchPattern, OutputHdrPatch, ScreenshotColorMode, SdrToHdrPatch,
        WindowHdrMatcher, WindowHdrRule,
    };
    use smithay::reexports::wayland_server::Display;

    use super::*;

    fn test_state() -> (Display<KylverState>, KylverState) {
        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-ipc-hdr-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        let primary = state.primary_output().expect("primary").id;
        state.outputs.get_mut(primary).expect("primary").info.name = "DP-1".to_owned();
        state
            .outputs
            .get_mut(primary)
            .expect("primary")
            .info
            .hdr_capable = true;
        (display, state)
    }

    #[test]
    fn hdr_ipc_dispatches_all_variants_and_rejects_non_finite_and_out_of_range() {
        let (_d, mut state) = test_state();

        // Reject NaN / Inf / out-of-range.
        assert!(
            !hdr(
                &mut state,
                HdrCommand::OutputSet {
                    output: "DP-1".to_owned(),
                    patch: OutputHdrPatch {
                        global_hdr_luminance_scale: Some(f32::NAN),
                        ..OutputHdrPatch::default()
                    },
                },
            )
            .is_ok()
        );
        assert!(
            !hdr(
                &mut state,
                HdrCommand::DefaultsSet {
                    sdr: Some(SdrToHdrPatch {
                        sdr_white_nits: Some(f32::INFINITY),
                        ..SdrToHdrPatch::default()
                    }),
                    hdr: None,
                },
            )
            .is_ok()
        );
        assert!(
            !hdr(
                &mut state,
                HdrCommand::OutputSet {
                    output: "DP-1".to_owned(),
                    patch: OutputHdrPatch {
                        global_hdr_luminance_scale: Some(0.1),
                        ..OutputHdrPatch::default()
                    },
                },
            )
            .is_ok()
        );

        // Exercise all command variants cleanly.
        assert!(hdr(&mut state, HdrCommand::Status).is_ok());
        assert!(hdr(&mut state, HdrCommand::Reload).is_ok());
        assert!(
            hdr(
                &mut state,
                HdrCommand::Popover {
                    action: HdrPopoverAction::Open,
                    window_id: None,
                },
            )
            .is_ok()
        );
        assert!(
            hdr(
                &mut state,
                HdrCommand::OutputGet {
                    output: "DP-1".to_owned(),
                },
            )
            .is_ok()
        );
        assert!(
            hdr(
                &mut state,
                HdrCommand::OutputSet {
                    output: "DP-1".to_owned(),
                    patch: OutputHdrPatch {
                        global_hdr_luminance_scale: Some(0.75),
                        ..OutputHdrPatch::default()
                    },
                },
            )
            .is_ok()
        );
        assert!(
            hdr(
                &mut state,
                HdrCommand::DefaultsSet {
                    sdr: Some(SdrToHdrPatch {
                        sdr_white_nits: Some(180.0),
                        ..SdrToHdrPatch::default()
                    }),
                    hdr: None,
                },
            )
            .is_ok()
        );
        assert!(hdr(&mut state, HdrCommand::CaptureGet).is_ok());
        assert!(
            hdr(
                &mut state,
                HdrCommand::CaptureSet {
                    patch: CaptureHdrPatch {
                        screenshot_mode: Some(ScreenshotColorMode::Both),
                        ..CaptureHdrPatch::default()
                    },
                },
            )
            .is_ok()
        );
        assert!(
            !hdr(
                &mut state,
                HdrCommand::WindowGet {
                    window_id: Some(999)
                }
            )
            .is_ok()
        );
        assert!(
            !hdr(
                &mut state,
                HdrCommand::WindowSet {
                    window_id: Some(999),
                    sdr: None,
                    hdr: None,
                },
            )
            .is_ok()
        );
        assert!(
            !hdr(
                &mut state,
                HdrCommand::WindowSave {
                    window_id: Some(999),
                    scope: HdrSaveScope::App,
                    label: None,
                    output_scoped: false,
                },
            )
            .is_ok()
        );
        assert!(
            !hdr(
                &mut state,
                HdrCommand::WindowReset {
                    window_id: Some(999),
                    delete_saved: false,
                },
            )
            .is_ok()
        );
        assert!(hdr(&mut state, HdrCommand::RuleList).is_ok());
        assert!(
            hdr(
                &mut state,
                HdrCommand::RuleUpsert {
                    rule: WindowHdrRule {
                        id: "app:mpv".to_owned(),
                        label: "mpv".to_owned(),
                        enabled: true,
                        matcher: WindowHdrMatcher {
                            app_id: MatchPattern::Exact("mpv".to_owned()),
                            title: None,
                            output_name: None,
                            output_serial: None,
                        },
                        sdr: SdrToHdrPatch::default(),
                        hdr: Default::default(),
                        session_gen: 0,
                    },
                },
            )
            .is_ok()
        );
        assert!(
            hdr(
                &mut state,
                HdrCommand::RuleDelete {
                    id: "app:mpv".to_owned(),
                },
            )
            .is_ok()
        );
        assert!(hdr(&mut state, HdrCommand::PresetList).is_ok());
        assert!(
            hdr(
                &mut state,
                HdrCommand::PresetApply {
                    target: HdrPresetTarget::Output {
                        name: "DP-1".to_owned(),
                    },
                    slug: "cinema".to_owned(),
                },
            )
            .is_ok()
        );
        assert!(hdr(&mut state, HdrCommand::SimulateNested { enabled: true }).is_ok());
        assert!(state.simulated_nested_hdr);

        // MonitorCommand::Set(hdr=true) -> temporary message -> Revert -> Set -> Confirm.
        let set_resp = handle(
            &mut state,
            MonitorCommand::Set {
                name: "DP-1".to_owned(),
                width: None,
                height: None,
                refresh_mhz: None,
                scale_120: None,
                transform: None,
                x: None,
                y: None,
                mirror_of: None,
                enabled: None,
                vrr: None,
                tearing: None,
                hdr: Some(true),
                confirm: false,
                suppress_confirm_popover: true,
            },
        );
        assert!(set_resp.is_ok());
        assert!(
            handle(
                &mut state,
                MonitorCommand::Revert {
                    name: "DP-1".to_owned(),
                },
            )
            .is_ok()
        );
        assert!(
            handle(
                &mut state,
                MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: None,
                    height: None,
                    refresh_mhz: None,
                    scale_120: None,
                    transform: None,
                    x: None,
                    y: None,
                    mirror_of: None,
                    enabled: None,
                    vrr: None,
                    tearing: None,
                    hdr: Some(true),
                    confirm: false,
                    suppress_confirm_popover: true,
                },
            )
            .is_ok()
        );
        assert!(
            handle(
                &mut state,
                MonitorCommand::Confirm {
                    name: "DP-1".to_owned(),
                },
            )
            .is_ok()
        );
    }

    #[test]
    fn force_hdr_capable_clear_fields_recomputes_capability_and_enriches_output_queries() {
        let (_d, mut state) = test_state();
        let primary = state.primary_output().expect("primary").id;
        state.outputs.get_mut(primary).expect("p").info.hdr_capable = false;

        // Enable force_hdr_capable via OutputSet -> output becomes capable, then enable HDR.
        assert!(
            hdr(
                &mut state,
                HdrCommand::OutputSet {
                    output: "DP-1".to_owned(),
                    patch: OutputHdrPatch {
                        force_hdr_capable: Some(true),
                        ..OutputHdrPatch::default()
                    },
                },
            )
            .is_ok()
        );
        assert!(state.outputs.get(primary).expect("p").info.hdr_capable);
        assert!(state.set_output_hdr_enabled("DP-1", true).is_ok());

        // Clearing ForceHdrCapable via clear_fields must recompute capability and tear down HDR.
        assert!(
            hdr(
                &mut state,
                HdrCommand::OutputSet {
                    output: "DP-1".to_owned(),
                    patch: OutputHdrPatch {
                        clear_fields: vec![kylver_tokens::hdr::OutputPatchField::ForceHdrCapable],
                        ..OutputHdrPatch::default()
                    },
                },
            )
            .is_ok()
        );
        assert!(!state.outputs.get(primary).expect("p").info.hdr_capable);
        assert!(!state.outputs.get(primary).expect("p").info.hdr_enabled);
        assert!(state.display_transaction().staged().is_none());

        // Enriched queries populate effective_peak_nits and hdr_revert_remaining_secs consistently.
        state.outputs.get_mut(primary).expect("p").info.hdr_capable = true;
        assert!(state.set_output_hdr_enabled("DP-1", true).is_ok());
        let get_resp = handle(
            &mut state,
            MonitorCommand::Get {
                name: Some("DP-1".to_owned()),
            },
        );
        let ControlResponse::Ok {
            data: Some(data), ..
        } = get_resp
        else {
            panic!("expected Ok with data, got {get_resp:?}");
        };
        assert!(data["effective_peak_nits"].as_u64().unwrap_or(0) > 0);
        assert!(data["hdr_revert_remaining_secs"].as_u64().unwrap_or(0) > 0);
        let status_resp = hdr(&mut state, HdrCommand::Status);
        let ControlResponse::Ok {
            data: Some(status_data),
            ..
        } = status_resp
        else {
            panic!("expected Ok with status data, got {status_resp:?}");
        };
        assert!(
            status_data["outputs"][0]["hdr_revert_remaining_secs"]
                .as_u64()
                .unwrap_or(0)
                > 0
        );
    }
}
